//! The user's Bluetooth controls (Settings → Bluetooth), shared between shell commands and
//! the BlueZ loop in `bt_setup.rs`: radio on/off (remembered in `<state_dir>/bluetooth.json`),
//! an on-demand scan while the Settings page is open, and the last published state.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use superbird_protocol::{BluetoothState, DaemonEvent};
use tokio::sync::{broadcast, Mutex, Notify};
use tracing::warn;

/// A scan requested from Settings stops by itself after this long (it slows tethering down).
pub const SCAN_LIMIT: Duration = Duration::from_secs(180);

#[derive(Debug, Serialize, Deserialize)]
struct Persisted {
    powered: bool,
}

impl Default for Persisted {
    fn default() -> Self {
        Self { powered: true }
    }
}

struct Inner {
    powered: bool,
    scan_until: Option<Instant>,
    /// Last connect failure, until the next action.
    error: Option<String>,
    /// Address whose last connect from Settings failed (shown as "click to forget").
    failed: Option<String>,
    state: BluetoothState,
    last_sent: Option<BluetoothState>,
}

pub struct BtControl {
    path: PathBuf,
    events: broadcast::Sender<DaemonEvent>,
    /// Wakes the BlueZ loop so a change applies now instead of on its next tick.
    pub wake: Notify,
    inner: Mutex<Inner>,
}

impl BtControl {
    pub fn new(state_dir: &Path, events: broadcast::Sender<DaemonEvent>) -> Self {
        let path = state_dir.join("bluetooth.json");
        let persisted: Persisted = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            events,
            wake: Notify::new(),
            inner: Mutex::new(Inner {
                powered: persisted.powered,
                scan_until: None,
                error: None,
                failed: None,
                state: BluetoothState { powered: persisted.powered, ..BluetoothState::default() },
                last_sent: None,
            }),
        }
    }

    /// Whether the user wants the radio on.
    pub async fn user_powered(&self) -> bool {
        self.inner.lock().await.powered
    }

    /// Turns the radio on or off and remembers it. The new state is published right away
    /// (the BlueZ loop applies it to the adapter).
    pub async fn set_powered(&self, on: bool) {
        {
            let mut g = self.inner.lock().await;
            g.powered = on;
            g.error = None;
            if !on {
                g.scan_until = None;
            }
            g.state.powered = on;
            g.state.scanning &= on;
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let raw = serde_json::to_string(&Persisted { powered: on }).unwrap_or_default();
        if let Err(err) = std::fs::write(&self.path, raw) {
            warn!(%err, path = %self.path.display(), "Could not remember the Bluetooth setting");
        }
        self.emit_if_changed().await;
        self.wake.notify_one();
    }

    /// Starts (for `SCAN_LIMIT`) or stops the Settings scan.
    pub async fn request_scan(&self, on: bool) {
        {
            let mut g = self.inner.lock().await;
            g.scan_until = on.then(|| Instant::now() + SCAN_LIMIT);
            if on {
                g.error = None;
            }
        }
        self.wake.notify_one();
    }

    /// Settings → Bluetooth is open and asked for a scan that hasn't run out yet.
    pub async fn scan_requested(&self) -> bool {
        self.inner.lock().await.scan_until.is_some_and(|t| Instant::now() < t)
    }

    pub async fn set_error(&self, error: Option<String>) {
        self.inner.lock().await.error = error;
    }

    pub async fn error(&self) -> Option<String> {
        self.inner.lock().await.error.clone()
    }

    /// Remembers (or clears) the device whose last connect from Settings failed.
    pub async fn set_failed(&self, address: Option<String>) {
        self.inner.lock().await.failed = address;
    }

    /// Replaces the published state (from the BlueZ loop) and emits it if it changed.
    pub async fn update(&self, mut state: BluetoothState) {
        {
            let mut g = self.inner.lock().await;
            for d in &mut state.devices {
                d.connect_failed = d.paired && !d.connected && g.failed.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&d.address));
            }
            g.state = state;
        }
        self.emit_if_changed().await;
    }

    pub async fn snapshot(&self) -> BluetoothState {
        self.inner.lock().await.state.clone()
    }

    async fn emit_if_changed(&self) {
        let mut g = self.inner.lock().await;
        if g.last_sent.as_ref() != Some(&g.state) {
            g.last_sent = Some(g.state.clone());
            let _ = self.events.send(DaemonEvent::BluetoothUpdated(g.state.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("thingos-bt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn power_setting_is_published_and_survives_a_restart() {
        let dir = temp_dir("power");
        let (tx, mut rx) = broadcast::channel(16);
        let bt = BtControl::new(&dir, tx.clone());
        assert!(bt.user_powered().await, "on by default");

        bt.set_powered(false).await;
        match rx.try_recv() {
            Ok(DaemonEvent::BluetoothUpdated(s)) => assert!(!s.powered),
            other => panic!("expected BluetoothUpdated, got {other:?}"),
        }
        assert!(!BtControl::new(&dir, tx).user_powered().await, "remembered");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scan_runs_until_stopped_and_turning_off_stops_it() {
        let dir = temp_dir("scan");
        let (tx, _rx) = broadcast::channel(16);
        let bt = BtControl::new(&dir, tx);
        assert!(!bt.scan_requested().await);
        bt.request_scan(true).await;
        assert!(bt.scan_requested().await);
        bt.request_scan(false).await;
        assert!(!bt.scan_requested().await);

        bt.request_scan(true).await;
        bt.set_powered(false).await;
        assert!(!bt.scan_requested().await, "no scanning with the radio off");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_failed_connect_marks_that_paired_device() {
        let dir = temp_dir("failed");
        let (tx, _rx) = broadcast::channel(16);
        let bt = BtControl::new(&dir, tx);
        let dev = |address: &str| superbird_protocol::BluetoothDevice {
            address: address.into(),
            name: address.into(),
            paired: true,
            ..Default::default()
        };
        bt.set_failed(Some("aa:01".into())).await;
        bt.update(BluetoothState { devices: vec![dev("AA:01"), dev("AA:02")], ..BluetoothState::default() }).await;
        let s = bt.snapshot().await;
        assert!(s.devices[0].connect_failed && !s.devices[1].connect_failed);
        bt.set_failed(None).await;
        bt.update(s).await;
        assert!(!bt.snapshot().await.devices[0].connect_failed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unchanged_state_is_not_sent_twice() {
        let dir = temp_dir("dedupe");
        let (tx, mut rx) = broadcast::channel(16);
        let bt = BtControl::new(&dir, tx);
        let s = BluetoothState { powered: true, scanning: true, ..BluetoothState::default() };
        bt.update(s.clone()).await;
        bt.update(s).await;
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
