//! Linux voice session: a per-session BlueZ HFP hands-free profile, the RFCOMM AT channel,
//! a SCO voice socket, and `arecord` for the mic (see `voice/mod.rs` for the RAM rationale).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use superbird_protocol::VoicePhase;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use super::audio::{self, Decimator};
use super::hfp::{take_lines, Hf, HfEvent, HF_FEATURES};
use super::Voice;
use crate::hardware::bt_devices::choose_phone;

const PROFILE_PATH: &str = "/org/thingos/hfp";
const HFP_HF_UUID: &str = "0000111e-0000-1000-8000-00805f9b34fb";
const HFP_AG_UUID: &str = "0000111f-0000-1000-8000-00805f9b34fb";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SCO_TIMEOUT: Duration = Duration::from_secs(6);
/// Cap on queued outgoing voice audio (~0.25 s at 8 kHz s16): a stalled link drops old
/// audio instead of growing memory.
const SCO_QUEUE_MAX: usize = 4_000;

// Linux Bluetooth socket constants (linux/bluetooth.h, sco.h, hci.h).
const AF_BLUETOOTH: i32 = 31;
const BTPROTO_HCI: i32 = 1;
const BTPROTO_SCO: i32 = 2;
const SOL_SCO: i32 = 17;
const SCO_OPTIONS: i32 = 1;

#[repr(C)]
struct SockaddrSco {
    family: libc::sa_family_t,
    bdaddr: [u8; 6],
}

#[repr(C)]
struct SockaddrHci {
    family: libc::sa_family_t,
    dev: u16,
    channel: u16,
}

#[repr(C)]
#[derive(Default)]
struct ScoOptions {
    mtu: u16,
}

/// Mic capture settings. Defaults match meta-superbird's PDM array routing (4-channel s32
/// at 16 kHz); confirm the PCM name and tune the gain on a real unit.
struct MicConfig {
    device: String,
    channels: usize,
    gain: f32,
}

impl MicConfig {
    fn from_env() -> Self {
        Self {
            device: std::env::var("SUPERBIRD_MIC_DEVICE").unwrap_or_else(|_| "plughw:0,0".into()),
            channels: std::env::var("SUPERBIRD_MIC_CHANNELS")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|c| (1..=8).contains(c))
                .unwrap_or(4),
            gain: std::env::var("SUPERBIRD_MIC_GAIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2.0),
        }
    }
}

struct Profile {
    fd_tx: mpsc::Sender<OwnedFd>,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    async fn release(&self) {}

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: zbus::zvariant::OwnedFd,
        _properties: HashMap<String, OwnedValue>,
    ) {
        info!(device = %device.as_str(), "Hands-free link to the phone opened");
        let _ = self.fd_tx.try_send(fd.into());
    }

    async fn request_disconnection(&self, _device: OwnedObjectPath) {}
}

fn dbus_err(e: zbus::Error) -> String {
    format!("Bluetooth error ({e})")
}

pub async fn run_session(voice: Arc<Voice>, mut cancel: watch::Receiver<bool>) -> Result<(), String> {
    let conn = zbus::Connection::system().await.map_err(dbus_err)?;
    let devices = crate::hardware::bt_setup::list_devices(&conn).await.map_err(dbus_err)?;
    let phone = choose_phone(&devices)
        .map(|p| p.path.clone())
        .ok_or_else(|| "Pair a phone first (Settings → Phone setup)".to_string())?;

    // The hands-free profile exists only for this session: when `conn` drops, BlueZ
    // unregisters it, so the phone never routes calls to the Car Thing otherwise.
    let (fd_tx, mut fd_rx) = mpsc::channel(1);
    conn.object_server()
        .at(PROFILE_PATH, Profile { fd_tx })
        .await
        .map_err(dbus_err)?;
    let mgr = zbus::Proxy::new(&conn, "org.bluez", "/org/bluez", "org.bluez.ProfileManager1")
        .await
        .map_err(dbus_err)?;
    let path = ObjectPath::try_from(PROFILE_PATH).map_err(|e| e.to_string())?;
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("Name", Value::from("ThingOS Voice"));
    opts.insert("Role", Value::from("client"));
    opts.insert("AutoConnect", Value::Bool(false));
    opts.insert("RequireAuthentication", Value::Bool(true));
    opts.insert("Version", Value::U16(0x0107));
    opts.insert("Features", Value::U16(HF_FEATURES as u16));
    mgr.call::<_, _, ()>("RegisterProfile", &(&path, HFP_HF_UUID, opts))
        .await
        .map_err(dbus_err)?;

    let result = session(&conn, &voice, &phone, &mut fd_rx, &mut cancel).await;

    if let Ok(dev) = zbus::Proxy::new(&conn, "org.bluez", phone.as_str(), "org.bluez.Device1").await {
        let _ = dev.call::<_, _, ()>("DisconnectProfile", &(HFP_AG_UUID,)).await;
    }
    let _ = mgr.call::<_, _, ()>("UnregisterProfile", &(&path,)).await;
    result
}

enum WorkerEvent {
    Active,
    Level(f32),
    Ended,
    Failed(String),
}

async fn session(
    conn: &zbus::Connection,
    voice: &Voice,
    phone: &str,
    fd_rx: &mut mpsc::Receiver<OwnedFd>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let dev = zbus::Proxy::new(conn, "org.bluez", phone, "org.bluez.Device1")
        .await
        .map_err(dbus_err)?;
    let connect = dev.call::<_, _, ()>("ConnectProfile", &(HFP_AG_UUID,));
    tokio::pin!(connect);
    let mut connect_done = false;
    let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(deadline);
    let rfcomm = loop {
        tokio::select! {
            r = &mut connect, if !connect_done => {
                connect_done = true;
                if let Err(err) = r {
                    // "Already connected" is fine; anything else means no hands-free link.
                    if !err.to_string().contains("AlreadyConnected") {
                        return Err(format!("The phone didn't accept a hands-free connection ({err})"));
                    }
                }
            }
            fd = fd_rx.recv() => break fd.ok_or("Bluetooth closed the hands-free link")?,
            _ = &mut deadline => return Err("The phone didn't answer the hands-free connection".into()),
            _ = cancel.changed() => return Ok(()),
        }
    };

    route_sco_over_hci();
    let listener = sco_listen().map_err(|e| format!("Can't open a voice link ({e})"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let worker = tokio::task::spawn_blocking({
        let stop = stop.clone();
        move || worker(rfcomm, listener, MicConfig::from_env(), stop, ev_tx)
    });

    let mut outcome = Ok(());
    loop {
        tokio::select! {
            ev = ev_rx.recv() => match ev {
                Some(WorkerEvent::Active) => voice.set(VoicePhase::Listening, 0.0, None).await,
                Some(WorkerEvent::Level(l)) => voice.set(VoicePhase::Listening, l, None).await,
                Some(WorkerEvent::Failed(m)) => {
                    stop.store(true, Ordering::Relaxed);
                    outcome = Err(m);
                }
                Some(WorkerEvent::Ended) | None => break,
            },
            _ = cancel.changed() => stop.store(true, Ordering::Relaxed),
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = worker.await;
    outcome
}

/// Blocking worker for one session: AT channel, SCO link and mic pump, multiplexed with poll.
fn worker(
    rfcomm: OwnedFd,
    listener: OwnedFd,
    mic_cfg: MicConfig,
    stop: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<WorkerEvent>,
) {
    let mut rf = File::from(rfcomm);
    let (mut hf, first) = Hf::start();
    let mut rx_buf: Vec<u8> = Vec::with_capacity(256);
    let mut sco: Option<OwnedFd> = None;
    let mut sco_mtu = 48usize;
    let mut sco_queue: Vec<u8> = Vec::with_capacity(SCO_QUEUE_MAX);
    let mut sco_deadline: Option<Instant> = None;
    let mut mic: Option<Child> = None;
    let mut mic_buf = vec![0u8; 4 * mic_cfg.channels * 320]; // 20 ms per read
    let mut mic_carry: Vec<u8> = Vec::new();
    let mut decim = Decimator::new();
    let mut level_acc: Vec<f32> = Vec::with_capacity(1_600);
    let mut last_level = Instant::now();
    let mut stopping_until: Option<Instant> = None;

    let fail = |m: &str| {
        let _ = tx.send(WorkerEvent::Failed(m.to_string()));
    };

    // Handles state-machine output; returns false when the session is over.
    let handle = |events: Vec<HfEvent>, hf: &mut Hf, rf: &mut File, sco_deadline: &mut Option<Instant>| -> bool {
        let mut queue = events;
        while !queue.is_empty() {
            let mut next = Vec::new();
            for ev in queue {
                match ev {
                    HfEvent::Send(cmd) => {
                        debug!(cmd = %cmd.trim_end(), "HFP ->");
                        if rf.write_all(cmd.as_bytes()).is_err() {
                            fail("The hands-free link dropped");
                            return false;
                        }
                    }
                    HfEvent::SlcReady => next.extend(hf.activate_voice()),
                    HfEvent::VoiceActive => {
                        *sco_deadline = Some(Instant::now() + SCO_TIMEOUT);
                        let _ = tx.send(WorkerEvent::Active);
                    }
                    HfEvent::VoiceEnded => {
                        let _ = tx.send(WorkerEvent::Ended);
                        return false;
                    }
                    HfEvent::Failed(m) => {
                        fail(&m);
                        return false;
                    }
                }
            }
            queue = next;
        }
        true
    };

    let mut running = handle(first, &mut hf, &mut rf, &mut sco_deadline);
    while running {
        let now = Instant::now();
        if stop.load(Ordering::Relaxed) && stopping_until.is_none() {
            let ev = hf.deactivate_voice();
            if ev.is_empty() {
                break;
            }
            stopping_until = Some(now + Duration::from_millis(1_500));
            running = handle(ev, &mut hf, &mut rf, &mut sco_deadline);
            continue;
        }
        if stopping_until.is_some_and(|t| now > t) {
            break;
        }
        if sco.is_none() && sco_deadline.is_some_and(|t| now > t) {
            fail("The phone didn't open a voice link");
            break;
        }

        let mut fds = vec![libc::pollfd { fd: rf.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        let listen_idx = (sco.is_none() && sco_deadline.is_some()).then(|| {
            fds.push(libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            fds.len() - 1
        });
        let mic_idx = mic.as_ref().and_then(|m| m.stdout.as_ref()).map(|out| {
            fds.push(libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            fds.len() - 1
        });
        // SAFETY: `fds` is a valid, correctly sized array for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            fail("Voice link error");
            break;
        }

        // AT channel.
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut chunk = [0u8; 256];
            match rf.read(&mut chunk) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(WorkerEvent::Ended);
                    break;
                }
                Ok(k) => {
                    rx_buf.extend_from_slice(&chunk[..k]);
                    for line in take_lines(&mut rx_buf) {
                        debug!(%line, "HFP <-");
                        let ev = hf.on_line(&line);
                        if !handle(ev, &mut hf, &mut rf, &mut sco_deadline) {
                            running = false;
                            break;
                        }
                    }
                    if rx_buf.len() > 1_024 {
                        rx_buf.clear(); // a misbehaving peer can't grow this
                    }
                }
            }
            if !running {
                break;
            }
        }

        // Phone opened the voice link: start the mic.
        if listen_idx.is_some_and(|i| fds[i].revents & libc::POLLIN != 0) {
            match sco_accept(&listener) {
                Ok(fd) => {
                    sco_mtu = sco_mtu_of(&fd);
                    info!(mtu = sco_mtu, "Voice link open; starting microphone");
                    sco = Some(fd);
                    match spawn_mic(&mic_cfg) {
                        Ok(child) => mic = Some(child),
                        Err(e) => {
                            fail(&format!("Can't open the microphone ({e})"));
                            break;
                        }
                    }
                }
                Err(e) => warn!(%e, "SCO accept failed"),
            }
        }

        // Mic -> SCO.
        if let Some(i) = mic_idx {
            if fds[i].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                let read = mic.as_mut().and_then(|m| m.stdout.as_mut()).map(|out| out.read(&mut mic_buf));
                match read {
                    Some(Ok(0)) | Some(Err(_)) | None => {
                        fail("The microphone stopped");
                        break;
                    }
                    Some(Ok(k)) => {
                        mic_carry.extend_from_slice(&mic_buf[..k]);
                        let frame = 4 * mic_cfg.channels;
                        let whole = mic_carry.len() / frame * frame;
                        let mono = audio::downmix_s32le(&mic_carry[..whole], mic_cfg.channels);
                        mic_carry.drain(..whole);
                        let narrow = decim.process(&mono);
                        level_acc.extend_from_slice(&narrow);
                        sco_queue.extend(audio::to_s16le(&narrow, mic_cfg.gain));
                        if sco_queue.len() > SCO_QUEUE_MAX {
                            let drop = sco_queue.len() - SCO_QUEUE_MAX;
                            sco_queue.drain(..drop);
                        }
                    }
                }
            }
        }
        if let Some(fd) = &sco {
            while sco_queue.len() >= sco_mtu {
                // SAFETY: the pointer/length come from a live slice.
                let sent = unsafe {
                    libc::send(fd.as_raw_fd(), sco_queue.as_ptr().cast(), sco_mtu, libc::MSG_DONTWAIT)
                };
                if sent <= 0 {
                    break; // link busy: keep it queued (bounded above)
                }
                sco_queue.drain(..sent as usize);
            }
            // The phone's reply audio has nowhere to go (no speaker): read and drop it so
            // kernel buffers don't fill.
            let mut sink = [0u8; 256];
            // SAFETY: as above.
            while unsafe { libc::recv(fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len(), libc::MSG_DONTWAIT) } > 0 {}
        }
        if last_level.elapsed() >= Duration::from_millis(100) && !level_acc.is_empty() {
            let _ = tx.send(WorkerEvent::Level(audio::level(&level_acc)));
            level_acc.clear();
            last_level = Instant::now();
        }
    }

    if let Some(mut child) = mic {
        let _ = child.kill();
        let _ = child.wait();
    }
    info!("Voice session closed");
}

fn spawn_mic(cfg: &MicConfig) -> io::Result<Child> {
    Command::new("arecord")
        .args(["-q", "-t", "raw", "-D", &cfg.device, "-f", "S32_LE", "-r"])
        .arg(audio::IN_RATE.to_string())
        .arg("-c")
        .arg(cfg.channels.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn sco_listen() -> io::Result<OwnedFd> {
    // SAFETY: plain socket syscalls; the fd is owned immediately so it can't leak.
    unsafe {
        let fd = libc::socket(AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_SCO);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let addr = SockaddrSco { family: AF_BLUETOOTH as libc::sa_family_t, bdaddr: [0; 6] };
        if libc::bind(fd, (&addr as *const SockaddrSco).cast(), std::mem::size_of::<SockaddrSco>() as libc::socklen_t) < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::listen(fd, 1) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(owned)
    }
}

fn sco_accept(listener: &OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: accept4 on a listening socket; the returned fd is owned immediately.
    unsafe {
        let fd = libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
        );
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }
}

fn sco_mtu_of(fd: &OwnedFd) -> usize {
    let mut opts = ScoOptions::default();
    let mut len = std::mem::size_of::<ScoOptions>() as libc::socklen_t;
    // SAFETY: `opts`/`len` are valid for the size we pass.
    let rc = unsafe {
        libc::getsockopt(fd.as_raw_fd(), SOL_SCO, SCO_OPTIONS, (&mut opts as *mut ScoOptions).cast(), &mut len)
    };
    if rc == 0 && opts.mtu > 0 {
        opts.mtu as usize
    } else {
        48
    }
}

/// Broadcom controllers route SCO to their PCM pins by default; this vendor command
/// (Write_SCO_PCM_Int_Param, routing = transport) sends it over HCI so the host can supply
/// the audio. Best effort; `SUPERBIRD_SCO_ROUTE=skip` disables it.
fn route_sco_over_hci() {
    if matches!(std::env::var("SUPERBIRD_SCO_ROUTE").as_deref(), Ok("skip")) {
        return;
    }
    // HCI command packet: type 0x01, opcode 0xFC1C (OGF 0x3F, OCF 0x01C), 5 params.
    let pkt: [u8; 9] = [0x01, 0x1c, 0xfc, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00];
    // SAFETY: raw HCI socket on hci0; fd owned for the duration and closed by OwnedFd.
    unsafe {
        let fd = libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI);
        if fd < 0 {
            warn!(err = %io::Error::last_os_error(), "Can't open HCI socket for SCO routing");
            return;
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let addr = SockaddrHci { family: AF_BLUETOOTH as libc::sa_family_t, dev: 0, channel: 0 };
        if libc::bind(fd, (&addr as *const SockaddrHci).cast(), std::mem::size_of::<SockaddrHci>() as libc::socklen_t) < 0
            || libc::write(owned.as_raw_fd(), pkt.as_ptr().cast(), pkt.len()) < 0
        {
            warn!(err = %io::Error::last_os_error(), "SCO-over-HCI routing command failed");
        }
    }
}
