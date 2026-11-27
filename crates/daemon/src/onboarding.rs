//! First-boot setup ("phone setup flow").
//!
//! The Car Thing has no keyboard and no Wi-Fi radio, so the phone provides both:
//!
//! 1. **Pair** — the device scans for phones and lists them; the user picks theirs with the
//!    dial and both screens show a passkey to confirm. iPhones don't show devices like this one
//!    in Settings → Bluetooth, so the device has to start the pairing. It also stays
//!    discoverable as `ThingOS-XXXX`, so Android phones can pair from their side
//!    (see `hardware::bt_setup`).
//! 2. **Connect** — the phone's Bluetooth tethering (iPhone Personal Hotspot / Android
//!    Bluetooth tethering) gives the device internet over Bluetooth PAN.
//! 3. **Finish** — once online the device looks up its time zone and city (`geoip`) and offers
//!    them on screen: a dial click finishes setup with them. The screen also shows a QR code for
//!    `http://<device-ip>:8891/setup?code=…`, where the time zone, weather city and calendar can
//!    be chosen by hand. The phone may not reach the device over its own hotspot, so the
//!    on-device path is what setup relies on.
//!
//! The step is *derived* from facts (setup finished? phone paired? network up?) rather than
//! stored, so a reboot mid-way resumes correctly. Only "setup finished" is persisted. A USB link
//! to a computer doesn't count as internet: the phone can't reach the device over it, so the
//! QR code would open a page the phone can't load.

use std::net::{IpAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use superbird_protocol::{DaemonEvent, NearbyPhone, NetworkLink, OnboardingState, OnboardingStep, SetupSuggestion};

use crate::geoip::Detected;
use tokio::sync::{broadcast, oneshot, Mutex};
use tracing::{info, warn};

/// Setup-code alphabet: no 0/O, 1/I/L look-alikes.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 6;
/// Wrong codes allowed before the setup page locks until the next boot.
const MAX_FAILED_CODES: u32 = 10;
/// How long a pairing confirmation waits for the user.
const PAIRING_TIMEOUT: Duration = Duration::from_secs(60);
/// Minimum spacing between "run setup again" prompts an app can trigger.
const RESTART_REQUEST_INTERVAL: Duration = Duration::from_secs(10);

/// Pure step logic, see module docs.
pub fn derive_step(done: bool, phone_paired: bool, network: NetworkLink) -> OnboardingStep {
    if done {
        OnboardingStep::Done
    } else if !matches!(network, NetworkLink::Offline | NetworkLink::Usb) {
        OnboardingStep::FinishOnPhone
    } else if phone_paired {
        OnboardingStep::ConnectInternet
    } else {
        OnboardingStep::PairPhone
    }
}

pub fn new_code() -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    (0..CODE_LEN)
        .map(|_| CODE_ALPHABET[rng.random_range(0..CODE_ALPHABET.len())] as char)
        .collect()
}

/// Constant-time comparison (case-insensitive, ignoring spaces/dashes the user may type).
pub fn code_matches(expected: &str, given: &str) -> bool {
    let norm = |s: &str| -> Vec<u8> {
        s.bytes()
            .filter(|b| !matches!(b, b' ' | b'-'))
            .map(|b| b.to_ascii_uppercase())
            .collect()
    };
    let (a, b) = (norm(expected), norm(given));
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.iter().zip(&b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// "ThingOS-4F2A": suffix from the Bluetooth address, else the machine id, else "DEV".
pub fn device_name() -> String {
    let from_bt = std::fs::read_to_string("/sys/class/bluetooth/hci0/address")
        .ok()
        .map(|a| a.trim().replace(':', ""))
        .filter(|a| a.len() >= 4);
    let from_machine = std::fs::read_to_string("/etc/machine-id")
        .ok()
        .map(|m| m.trim().to_string())
        .filter(|m| m.len() >= 4);
    let suffix = from_bt
        .map(|a| a[a.len() - 4..].to_ascii_uppercase())
        .or_else(|| from_machine.map(|m| m[..4].to_ascii_uppercase()))
        .unwrap_or_else(|| "DEV".into());
    format!("ThingOS-{suffix}")
}

/// IPv4 address the device would use to reach the internet (no packets are sent).
fn primary_ipv4() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// Setup page URL for the QR code. `SUPERBIRD_SETUP_HOST` overrides the host (e.g. for USB,
/// where `thingos.local` works); otherwise the device's outbound IPv4, else its mDNS name.
pub fn setup_url(code: &str, port: u16) -> String {
    page_url("setup", code, port)
}

/// `http://<device>:<port>/<page>?code=<code>`, reachable from the phone (see `setup_url`).
pub fn page_url(page: &str, code: &str, port: u16) -> String {
    let host = std::env::var("SUPERBIRD_SETUP_HOST")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| primary_ipv4().map(|ip| ip.to_string()))
        .unwrap_or_else(|| {
            let name = std::env::var("SUPERBIRD_HOSTNAME").unwrap_or_else(|_| "thingos".into());
            format!("{name}.local")
        });
    format!("http://{host}:{port}/{page}?code={code}")
}

/// IANA zone name check ("America/Chicago", "Etc/GMT+5", "UTC") before it reaches `timedatectl`.
pub fn valid_timezone(tz: &str) -> bool {
    !tz.is_empty()
        && tz.len() <= 64
        && !tz.contains("..")
        && !tz.starts_with('/')
        && tz.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
}

/// Sets the system time zone. `Ok(true)` when applied, `Ok(false)` in host dev (never touches
/// the developer's machine), `Err` with a short reason otherwise.
pub async fn apply_timezone(tz: &str) -> Result<bool, String> {
    if !valid_timezone(tz) {
        return Err("invalid time zone".into());
    }
    #[cfg(target_os = "linux")]
    {
        let status = tokio::process::Command::new("timedatectl")
            .args(["set-timezone", tz])
            .status()
            .await
            .map_err(|e| e.to_string())?;
        if status.success() {
            info!(%tz, "Time zone set");
            Ok(true)
        } else {
            Err(format!("timedatectl exited with {status}"))
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        info!(%tz, "Host dev: not changing this machine's time zone");
        Ok(false)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Persisted {
    done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeError {
    Wrong,
    LockedOut,
    AlreadyDone,
}

struct Inner {
    done: bool,
    code: String,
    failed: u32,
    phone_name: Option<String>,
    phone_address: Option<String>,
    phone_can_tether: bool,
    passkey: Option<u32>,
    pending: Option<oneshot::Sender<bool>>,
    nearby: Vec<NearbyPhone>,
    pairing_with: Option<String>,
    pair_error: Option<String>,
    detected: Option<Detected>,
    last_sent: Option<OnboardingState>,
    last_restart_request: Option<Instant>,
}

pub struct Onboarding {
    path: PathBuf,
    port: u16,
    device_name: String,
    events: broadcast::Sender<DaemonEvent>,
    inner: Mutex<Inner>,
}

impl Onboarding {
    /// Loads `<state_dir>/onboarding.json`. `SUPERBIRD_SKIP_ONBOARDING=1` treats setup as done.
    pub fn new(state_dir: &Path, port: u16, events: broadcast::Sender<DaemonEvent>) -> Self {
        let path = state_dir.join("onboarding.json");
        let persisted: Persisted = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let skip = matches!(std::env::var("SUPERBIRD_SKIP_ONBOARDING").as_deref(), Ok("1" | "true"));
        let done = persisted.done || skip;
        let name = device_name();
        if !done {
            info!(device = %name, "First-boot setup is pending");
        }
        Self {
            path,
            port,
            device_name: name,
            events,
            inner: Mutex::new(Inner {
                done,
                code: new_code(),
                failed: 0,
                phone_name: None,
                phone_address: None,
                phone_can_tether: false,
                passkey: None,
                pending: None,
                nearby: Vec::new(),
                pairing_with: None,
                pair_error: None,
                detected: None,
                last_sent: None,
                last_restart_request: None,
            }),
        }
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub async fn is_done(&self) -> bool {
        self.inner.lock().await.done
    }

    fn build(&self, g: &Inner, network: NetworkLink) -> OnboardingState {
        let step = derive_step(g.done, g.phone_name.is_some(), network);
        OnboardingState {
            step,
            device_name: self.device_name.clone(),
            phone_name: g.phone_name.clone(),
            phone_address: g.phone_address.clone(),
            phone_can_tether: g.phone_can_tether,
            passkey: g.passkey,
            setup_url: (step == OnboardingStep::FinishOnPhone).then(|| setup_url(&g.code, self.port)),
            setup_code: if g.done { String::new() } else { g.code.clone() },
            nearby: if step == OnboardingStep::PairPhone { g.nearby.clone() } else { Vec::new() },
            pairing_with: g.pairing_with.clone(),
            pair_error: g.pair_error.clone(),
            suggestion: g
                .detected
                .as_ref()
                .filter(|_| step == OnboardingStep::FinishOnPhone)
                .map(|d| SetupSuggestion { timezone: d.timezone.clone(), place: d.place() }),
        }
    }

    pub async fn state(&self, network: NetworkLink) -> OnboardingState {
        let g = self.inner.lock().await;
        self.build(&g, network)
    }

    /// Recomputes the state and emits `OnboardingUpdated` if it changed.
    pub async fn publish(&self, network: NetworkLink) {
        let mut g = self.inner.lock().await;
        let state = self.build(&g, network);
        if g.last_sent.as_ref() != Some(&state) {
            g.last_sent = Some(state.clone());
            let _ = self.events.send(DaemonEvent::OnboardingUpdated(state));
        }
    }

    /// Paired phone name (from the Bluetooth poller), or `None` when no phone is connected.
    pub async fn set_phone(&self, name: Option<String>) {
        self.inner.lock().await.phone_name = name;
    }

    /// Phones from the device's Bluetooth scan (empty when not scanning).
    pub async fn set_nearby(&self, phones: Vec<NearbyPhone>) {
        self.inner.lock().await.nearby = phones;
    }

    /// Marks a device-started pairing as running. Returns `false` if one already is.
    pub async fn begin_pairing(&self, phone: &str) -> bool {
        let mut g = self.inner.lock().await;
        if g.pairing_with.is_some() {
            return false;
        }
        g.pairing_with = Some(phone.to_string());
        g.pair_error = None;
        true
    }

    /// Ends a device-started pairing, with the reason if it failed.
    pub async fn end_pairing(&self, error: Option<String>) {
        let mut g = self.inner.lock().await;
        g.pairing_with = None;
        g.pair_error = error;
    }

    /// Location looked up once online (`geoip`), offered on the last step.
    pub async fn set_detected(&self, detected: Detected) {
        self.inner.lock().await.detected = Some(detected);
    }

    pub async fn detected(&self) -> Option<Detected> {
        self.inner.lock().await.detected.clone()
    }

    /// (device being paired, last pairing error), for Settings → Bluetooth.
    pub async fn pairing_status(&self) -> (Option<String>, Option<String>) {
        let g = self.inner.lock().await;
        (g.pairing_with.clone(), g.pair_error.clone())
    }

    pub async fn is_pairing(&self) -> bool {
        self.inner.lock().await.pairing_with.is_some()
    }

    /// The paired phone's address and whether it offers internet sharing.
    pub async fn set_phone_link(&self, address: Option<String>, can_tether: bool) {
        let mut g = self.inner.lock().await;
        g.phone_address = address;
        g.phone_can_tether = can_tether;
    }

    /// Validates a setup-page code, counting failures toward a lockout.
    pub async fn check_code(&self, given: &str) -> Result<(), CodeError> {
        let mut g = self.inner.lock().await;
        if g.done {
            return Err(CodeError::AlreadyDone);
        }
        if g.failed >= MAX_FAILED_CODES {
            return Err(CodeError::LockedOut);
        }
        if code_matches(&g.code, given) {
            Ok(())
        } else {
            g.failed += 1;
            Err(CodeError::Wrong)
        }
    }

    /// Marks setup finished (from the setup page, or skipped on the device) and persists it.
    pub async fn complete(&self, network: NetworkLink) {
        {
            let mut g = self.inner.lock().await;
            g.done = true;
            if let Some(tx) = g.pending.take() {
                let _ = tx.send(false);
            }
            g.passkey = None;
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let raw = serde_json::to_string_pretty(&Persisted { done: true }).unwrap_or_default();
        if let Err(err) = std::fs::write(&self.path, raw) {
            warn!(%err, path = %self.path.display(), "Could not persist onboarding state");
        }
        info!("First-boot setup complete");
        self.publish(network).await;
    }

    /// An app asked to run setup again. Returns `false` while setup is already running or if
    /// the last request was under 10 s ago (so an app can't nag the user with prompts).
    pub async fn request_restart(&self) -> bool {
        let mut g = self.inner.lock().await;
        if !g.done {
            return false;
        }
        let now = Instant::now();
        if g.last_restart_request.is_some_and(|t| now.duration_since(t) < RESTART_REQUEST_INTERVAL) {
            return false;
        }
        g.last_restart_request = Some(now);
        true
    }

    /// Runs setup again (user confirmed on the device): new one-time code, wrong-code counter
    /// reset, Bluetooth pairing open again. Persisted so a reboot resumes setup.
    pub async fn restart(&self, network: NetworkLink) {
        {
            let mut g = self.inner.lock().await;
            g.done = false;
            g.code = new_code();
            g.failed = 0;
            g.passkey = None;
        }
        let raw = serde_json::to_string_pretty(&Persisted { done: false }).unwrap_or_default();
        if let Err(err) = std::fs::write(&self.path, raw) {
            warn!(%err, path = %self.path.display(), "Could not persist onboarding state");
        }
        info!("Phone setup restarted");
        self.publish(network).await;
    }

    /// Called by the Bluetooth agent: shows `passkey` and waits for the user's answer
    /// (dial click = accept, Back = reject). Times out as a rejection.
    pub async fn confirm_pairing(&self, passkey: u32, network: NetworkLink) -> bool {
        let rx = {
            let mut g = self.inner.lock().await;
            let (tx, rx) = oneshot::channel();
            if let Some(old) = g.pending.replace(tx) {
                let _ = old.send(false);
            }
            g.passkey = Some(passkey);
            rx
        };
        self.publish(network).await;
        let accepted = matches!(tokio::time::timeout(PAIRING_TIMEOUT, rx).await, Ok(Ok(true)));
        self.inner.lock().await.passkey = None;
        self.publish(network).await;
        info!(accepted, "Bluetooth pairing confirmation answered");
        accepted
    }

    /// The user's answer from the shell (`ShellCommand::ConfirmPairing`).
    pub async fn answer_pairing(&self, accept: bool) {
        if let Some(tx) = self.inner.lock().await.pending.take() {
            let _ = tx.send(accept);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_follows_facts() {
        use NetworkLink::*;
        use OnboardingStep::*;
        assert_eq!(derive_step(false, false, Offline), PairPhone);
        assert_eq!(derive_step(false, true, Offline), ConnectInternet);
        assert_eq!(derive_step(false, true, BtPan), FinishOnPhone);
        assert_eq!(derive_step(false, false, Usb), PairPhone, "a computer's USB link is not the phone's internet");
        assert_eq!(derive_step(false, true, Usb), ConnectInternet);
        assert_eq!(derive_step(false, false, Wifi), FinishOnPhone);
        assert_eq!(derive_step(true, false, Offline), Done);
    }

    #[test]
    fn codes_are_unambiguous_and_compared_loosely() {
        let code = new_code();
        assert_eq!(code.len(), CODE_LEN);
        assert!(code.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert!(code_matches("ABC234", "abc-234"));
        assert!(code_matches("ABC234", " ABC 234 "));
        assert!(!code_matches("ABC234", "ABC235"));
        assert!(!code_matches("ABC234", "ABC23"));
        assert!(!code_matches("", ""));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("thingos-onb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[tokio::test]
    async fn wrong_codes_lock_out_and_completion_persists() {
        let dir = temp_dir("lock");
        let (tx, mut rx) = broadcast::channel(16);
        let onb = Onboarding::new(&dir, 8891, tx.clone());
        let code = onb.inner.lock().await.code.clone();
        for _ in 0..MAX_FAILED_CODES {
            assert_eq!(onb.check_code("WRONG1").await, Err(CodeError::Wrong));
        }
        assert_eq!(onb.check_code(&code).await, Err(CodeError::LockedOut));

        onb.complete(NetworkLink::BtPan).await;
        assert_eq!(onb.check_code(&code).await, Err(CodeError::AlreadyDone));
        let mut saw_done = false;
        while let Ok(DaemonEvent::OnboardingUpdated(s)) = rx.try_recv() {
            saw_done |= s.step == OnboardingStep::Done;
        }
        assert!(saw_done);
        // A fresh instance (next boot) reads the persisted state.
        assert!(Onboarding::new(&dir, 8891, tx).is_done().await);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_confirmation_shows_passkey_until_answered() {
        let dir = temp_dir("pair");
        let (tx, _rx) = broadcast::channel(16);
        let onb = std::sync::Arc::new(Onboarding::new(&dir, 8891, tx));
        let waiter = {
            let onb = onb.clone();
            tokio::spawn(async move { onb.confirm_pairing(123_456, NetworkLink::Offline).await })
        };
        // Wait until the passkey is visible, then accept.
        for _ in 0..50 {
            if onb.state(NetworkLink::Offline).await.passkey == Some(123_456) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(onb.state(NetworkLink::Offline).await.passkey, Some(123_456));
        onb.answer_pairing(true).await;
        assert!(waiter.await.unwrap());
        assert_eq!(onb.state(NetworkLink::Offline).await.passkey, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn restart_reopens_setup_with_a_new_code() {
        let dir = temp_dir("restart");
        let (tx, _rx) = broadcast::channel(16);
        let onb = Onboarding::new(&dir, 8891, tx.clone());
        assert!(!onb.request_restart().await, "nothing to restart while setup is pending");
        onb.complete(NetworkLink::Usb).await;

        assert!(onb.request_restart().await);
        assert!(!onb.request_restart().await, "rate-limited");

        let old_code = onb.inner.lock().await.code.clone();
        onb.restart(NetworkLink::BtPan).await;
        let s = onb.state(NetworkLink::BtPan).await;
        assert_eq!(s.step, OnboardingStep::FinishOnPhone);
        assert_ne!(s.setup_code, old_code, "a fresh one-time code");
        assert_eq!(onb.check_code(&old_code).await, Err(CodeError::Wrong));
        assert_eq!(onb.check_code(&s.setup_code).await, Ok(()));
        assert!(!Onboarding::new(&dir, 8891, tx).is_done().await, "restart survives a reboot");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn nearby_phones_show_only_while_pairing_and_one_pairing_at_a_time() {
        let dir = temp_dir("nearby");
        let (tx, _rx) = broadcast::channel(16);
        let onb = Onboarding::new(&dir, 8891, tx);
        let phone = NearbyPhone { address: "AA:BB:CC:DD:EE:FF".into(), name: "iPhone".into() };
        onb.set_nearby(vec![phone.clone()]).await;
        assert_eq!(onb.state(NetworkLink::Offline).await.nearby, vec![phone.clone()]);
        assert!(onb.state(NetworkLink::BtPan).await.nearby.is_empty(), "not listed once online");

        assert!(onb.begin_pairing("iPhone").await);
        assert!(!onb.begin_pairing("iPhone").await, "already pairing");
        assert_eq!(onb.state(NetworkLink::Offline).await.pairing_with.as_deref(), Some("iPhone"));
        onb.end_pairing(Some("Declined on the phone".into())).await;
        let s = onb.state(NetworkLink::Offline).await;
        assert_eq!((s.pairing_with, s.pair_error.as_deref()), (None, Some("Declined on the phone")));
        assert!(onb.begin_pairing("iPhone").await);
        assert_eq!(onb.state(NetworkLink::Offline).await.pair_error, None, "cleared on retry");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn timezone_names_are_validated() {
        for ok in ["America/Chicago", "Etc/GMT+5", "UTC", "America/Argentina/Buenos_Aires", "Etc/GMT-14"] {
            assert!(valid_timezone(ok), "{ok}");
        }
        for bad in ["", "../etc/passwd", "/etc/localtime", "America/Chicago; reboot", "Europe/Kyiv\n"] {
            assert!(!valid_timezone(bad), "{bad:?}");
        }
    }

    #[test]
    fn setup_url_uses_override_host() {
        // SAFETY: test-only env mutation; this test doesn't run concurrently with readers of it.
        unsafe { std::env::set_var("SUPERBIRD_SETUP_HOST", "thingos.local") };
        assert_eq!(setup_url("ABC234", 8891), "http://thingos.local:8891/setup?code=ABC234");
        unsafe { std::env::remove_var("SUPERBIRD_SETUP_HOST") };
    }
}
