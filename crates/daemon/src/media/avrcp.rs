//! BlueZ AVRCP (`org.bluez.MediaPlayer1` + `org.bluez.MediaTransport1`) media bridge.
//!
//! Works with both iPhone and Android phones over standard Bluetooth A2DP/AVRCP without MFi or
//! any proprietary protocol. On Linux (the Car Thing target), this talks directly to `bluetoothd`
//! over the D-Bus system bus via `zbus`. On macOS host dev builds, the D-Bus loop is stubbed out
//! while all metadata/volume parsing stays active and unit-tested.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use superbird_protocol::MediaState;
use tokio::sync::{mpsc, RwLock};
use tracing::info;

use super::MediaCommand;

/// BlueZ `MediaTransport1.Volume` range is 0..=127 (AVRCP absolute volume).
pub const AVRCP_MAX_VOLUME: u16 = 127;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AvrcpTrackMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AvrcpPlayerSnapshot {
    pub player_path: Option<String>,
    pub transport_path: Option<String>,
    pub device_name: Option<String>,
    pub status: String,
    pub position_ms: u64,
    pub volume_pct: u8,
    pub track: AvrcpTrackMetadata,
}

impl AvrcpPlayerSnapshot {
    pub fn is_connected(&self) -> bool {
        self.player_path.is_some()
    }

    pub fn to_media_state(&self) -> MediaState {
        MediaState {
            track_title: if self.track.title.is_empty() {
                "Bluetooth Audio".into()
            } else {
                self.track.title.clone()
            },
            artist: self.track.artist.clone(),
            album: self.track.album.clone(),
            artwork_path: None,
            artwork_file: None,
            is_playing: parse_avrcp_playing(&self.status),
            position_ms: self.position_ms,
            duration_ms: self.track.duration_ms,
            volume_pct: self.volume_pct,
        }
    }
}

pub fn parse_avrcp_playing(status: &str) -> bool {
    status.eq_ignore_ascii_case("playing")
}

pub fn avrcp_volume_to_pct(vol: u16) -> u8 {
    let clamped = vol.min(AVRCP_MAX_VOLUME) as u32;
    ((clamped * 100 + (AVRCP_MAX_VOLUME as u32 / 2)) / AVRCP_MAX_VOLUME as u32).min(100) as u8
}

pub fn pct_to_avrcp_volume(pct: u8) -> u16 {
    let clamped = pct.min(100) as u32;
    ((clamped * AVRCP_MAX_VOLUME as u32 + 50) / 100).min(AVRCP_MAX_VOLUME as u32) as u16
}

pub struct AvrcpBridge {
    connected: AtomicBool,
    snapshot: RwLock<AvrcpPlayerSnapshot>,
    cmd_tx: mpsc::UnboundedSender<MediaCommand>,
}

impl AvrcpBridge {
    /// Spawns the BlueZ AVRCP listener task and invokes `on_update` whenever the phone's
    /// playback state or metadata changes.
    pub fn spawn<F>(on_update: F) -> Arc<Self>
    where
        F: Fn(AvrcpPlayerSnapshot) + Send + Sync + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let bridge = Arc::new(Self {
            connected: AtomicBool::new(false),
            snapshot: RwLock::new(AvrcpPlayerSnapshot::default()),
            cmd_tx,
        });

        let bridge_bg = bridge.clone();
        tokio::spawn(async move {
            run_loop(bridge_bg, cmd_rx, Arc::new(on_update)).await;
        });

        bridge
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub async fn snapshot(&self) -> AvrcpPlayerSnapshot {
        self.snapshot.read().await.clone()
    }

    /// Sends a playback or volume command to the connected Bluetooth phone.
    /// Returns `true` if a BlueZ AVRCP player is connected and accepted the command.
    pub fn send_command(&self, cmd: MediaCommand) -> bool {
        if !self.is_connected() {
            return false;
        }
        self.cmd_tx.send(cmd).is_ok()
    }

    /// Enables BlueZ `org.bluez.Adapter1` discovery & pairing under `alias` (the device's
    /// `ThingOS-XXXX` name, same as first-boot setup) for `timeout_secs` seconds on Linux.
    /// Returns `Ok(true)` on Linux or `Ok(false)` in host dev mode.
    pub async fn set_discoverable(&self, timeout_secs: u32, alias: &str) -> anyhow::Result<bool> {
        #[cfg(target_os = "linux")]
        {
            use zbus::zvariant::Value;
            let conn = zbus::Connection::system().await?;
            let proxy = zbus::Proxy::new(
                &conn,
                "org.bluez",
                "/org/bluez/hci0",
                "org.freedesktop.DBus.Properties",
            )
            .await?;
            let _: () = proxy
                .call("Set", &("org.bluez.Adapter1", "Alias", Value::from(alias)))
                .await?;
            let _: () = proxy
                .call("Set", &("org.bluez.Adapter1", "Powered", Value::Bool(true)))
                .await?;
            let _: () = proxy
                .call("Set", &("org.bluez.Adapter1", "Pairable", Value::Bool(true)))
                .await?;
            let _: () = proxy
                .call(
                    "Set",
                    &(
                        "org.bluez.Adapter1",
                        "DiscoverableTimeout",
                        Value::U32(timeout_secs),
                    ),
                )
                .await?;
            let _: () = proxy
                .call(
                    "Set",
                    &("org.bluez.Adapter1", "Discoverable", Value::Bool(timeout_secs > 0)),
                )
                .await?;
            info!(timeout_secs, "BlueZ adapter discovery updated");
            Ok(true)
        }
        #[cfg(not(target_os = "linux"))]
        {
            info!(timeout_secs, %alias, "Host dev mode: simulated BlueZ discovery enable");
            Ok(false)
        }
    }
}

#[cfg(not(target_os = "linux"))]
async fn run_loop<F>(
    _bridge: Arc<AvrcpBridge>,
    mut cmd_rx: mpsc::UnboundedReceiver<MediaCommand>,
    _on_update: Arc<F>,
) where
    F: Fn(AvrcpPlayerSnapshot) + Send + Sync + 'static,
{
    info!("BlueZ AVRCP bridge inactive on non-Linux host (use Linux/Car Thing target for D-Bus)");
    while cmd_rx.recv().await.is_some() {}
}

#[cfg(target_os = "linux")]
async fn run_loop<F>(
    bridge: Arc<AvrcpBridge>,
    mut cmd_rx: mpsc::UnboundedReceiver<MediaCommand>,
    on_update: Arc<F>,
) where
    F: Fn(AvrcpPlayerSnapshot) + Send + Sync + 'static,
{
    use std::collections::HashMap;
    use std::time::Duration;
    use tracing::{debug, warn};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    loop {
        let conn = match zbus::Connection::system().await {
            Ok(c) => c,
            Err(err) => {
                warn!(%err, "BlueZ AVRCP: system D-Bus unavailable; retrying in 5s");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        info!("BlueZ AVRCP: connected to system D-Bus");
        let mut poll = tokio::time::interval(Duration::from_secs(2));

        loop {
            tokio::select! {
                _ = poll.tick() => {
                    match fetch_bluez_snapshot(&conn).await {
                        Ok(snap) => {
                            let connected = snap.is_connected();
                            bridge.connected.store(connected, Ordering::Relaxed);
                            let changed = {
                                let mut cur = bridge.snapshot.write().await;
                                if *cur != snap {
                                    *cur = snap.clone();
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                debug!(connected, status = %snap.status, title = %snap.track.title, "AVRCP state updated");
                                on_update(snap);
                            }
                        }
                        Err(err) => {
                            warn!(%err, "BlueZ AVRCP: ObjectManager query failed; reconnecting");
                            bridge.connected.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { return };
                    let snap = bridge.snapshot.read().await.clone();
                    if let Err(err) = exec_bluez_command(&conn, &snap, cmd).await {
                        warn!(%err, "BlueZ AVRCP command failed");
                    }
                }
            }
        }

        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

    async fn fetch_bluez_snapshot(conn: &zbus::Connection) -> zbus::Result<AvrcpPlayerSnapshot> {
        let proxy = zbus::Proxy::new(
            conn,
            "org.bluez",
            "/",
            "org.freedesktop.DBus.ObjectManager",
        )
        .await?;
        let objects: ManagedObjects = proxy.call("GetManagedObjects", &()).await?;

        let mut snap = AvrcpPlayerSnapshot::default();
        for (path, ifaces) in &objects {
            if let Some(player) = ifaces.get("org.bluez.MediaPlayer1") {
                snap.player_path = Some(path.as_str().to_string());
                if let Some(v) = player.get("Status").and_then(|v| v.downcast_ref::<String>().ok()) {
                    snap.status = v;
                }
                if let Some(v) = player.get("Position").and_then(|v| v.downcast_ref::<u32>().ok()) {
                    snap.position_ms = v as u64;
                }
                if let Some(track_val) = player.get("Track") {
                    if let Ok(dict) = track_val.downcast_ref::<zbus::zvariant::Dict>() {
                        if let Ok(Some(t)) = dict.get::<&str, String>(&"Title") {
                            snap.track.title = t;
                        }
                        if let Ok(Some(a)) = dict.get::<&str, String>(&"Artist") {
                            snap.track.artist = a;
                        }
                        if let Ok(Some(al)) = dict.get::<&str, String>(&"Album") {
                            snap.track.album = al;
                        }
                        if let Ok(Some(d)) = dict.get::<&str, u32>(&"Duration") {
                            snap.track.duration_ms = d as u64;
                        }
                    }
                }
            }
            if let Some(transport) = ifaces.get("org.bluez.MediaTransport1") {
                snap.transport_path = Some(path.as_str().to_string());
                if let Some(v) = transport.get("Volume").and_then(|v| v.downcast_ref::<u16>().ok()) {
                    snap.volume_pct = avrcp_volume_to_pct(v);
                }
            }
            if snap.device_name.is_none() {
                if let Some(dev) = ifaces.get("org.bluez.Device1") {
                    let connected = dev
                        .get("Connected")
                        .and_then(|v| v.downcast_ref::<bool>().ok())
                        .unwrap_or(false);
                    if connected {
                        snap.device_name = dev
                            .get("Alias")
                            .or_else(|| dev.get("Name"))
                            .and_then(|v| v.downcast_ref::<String>().ok());
                    }
                }
            }
        }
        Ok(snap)
    }

    async fn exec_bluez_command(
        conn: &zbus::Connection,
        snap: &AvrcpPlayerSnapshot,
        cmd: MediaCommand,
    ) -> zbus::Result<()> {
        match cmd {
            MediaCommand::SetVolume(pct) => {
                if let Some(path) = &snap.transport_path {
                    let proxy = zbus::Proxy::new(
                        conn,
                        "org.bluez",
                        path.as_str(),
                        "org.freedesktop.DBus.Properties",
                    )
                    .await?;
                    let vol = pct_to_avrcp_volume(pct);
                    let _: () = proxy
                        .call("Set", &("org.bluez.MediaTransport1", "Volume", Value::U16(vol)))
                        .await?;
                }
            }
            other => {
                let Some(path) = &snap.player_path else {
                    return Ok(());
                };
                let proxy =
                    zbus::Proxy::new(conn, "org.bluez", path.as_str(), "org.bluez.MediaPlayer1")
                        .await?;
                let method = match other {
                    MediaCommand::TogglePlay => {
                        if parse_avrcp_playing(&snap.status) {
                            "Pause"
                        } else {
                            "Play"
                        }
                    }
                    MediaCommand::Play => "Play",
                    MediaCommand::Pause => "Pause",
                    MediaCommand::Next => "Next",
                    MediaCommand::Previous => "Previous",
                    MediaCommand::SetVolume(_) | MediaCommand::TransferDevice(_) => return Ok(()),
                };
                let _: () = proxy.call(method, &()).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_avrcp_volume_both_ways() {
        assert_eq!(avrcp_volume_to_pct(0), 0);
        assert_eq!(avrcp_volume_to_pct(127), 100);
        assert_eq!(avrcp_volume_to_pct(64), 50);
        assert_eq!(pct_to_avrcp_volume(0), 0);
        assert_eq!(pct_to_avrcp_volume(100), 127);
        assert_eq!(pct_to_avrcp_volume(50), 64);
    }

    #[test]
    fn snapshot_maps_to_media_state() {
        let snap = AvrcpPlayerSnapshot {
            player_path: Some("/org/bluez/hci0/dev_AA_BB/player0".into()),
            transport_path: None,
            device_name: Some("iPhone".into()),
            status: "playing".into(),
            position_ms: 42_000,
            volume_pct: 75,
            track: AvrcpTrackMetadata {
                title: "Awake".into(),
                artist: "Tycho".into(),
                album: "Awake".into(),
                duration_ms: 283_000,
            },
        };
        assert!(snap.is_connected());
        let state = snap.to_media_state();
        assert_eq!(state.track_title, "Awake");
        assert_eq!(state.artist, "Tycho");
        assert!(state.is_playing);
        assert_eq!(state.volume_pct, 75);
    }
}
