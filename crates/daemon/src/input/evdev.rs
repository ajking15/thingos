//! Raw Linux `evdev` reader and deterministic hardware input state machine for the
//! Spotify Car Thing (Superbird).
//!
//! Reads `/dev/input/event*` directly using the kernel's 24-byte `struct input_event` ABI
//! (zero external dependencies), maps Superbird hardware controls, and runs a finite-state
//! machine that detects:
//!   - Rotary dial clockwise / counter-clockwise ticks (`InputEvent::DialRotate`)
//!   - Short press (`PressKind::Short`)
//!   - Long press (`PressKind::Long`, fires immediately once held >= `long_press_ms`)
//!   - Double press (`PressKind::Double`, when two short presses occur within `double_tap_ms`)
//!   - Emergency Home escape chord (`InputEvent::EmergencyHome`, 5 rapid presses of Back or Top5)

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use superbird_protocol::{HardwareButton, InputEvent, PressKind};

// Linux input event types (`linux/input-event-codes.h`).
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;

// Linux keycodes emitted by the Superbird gpio-keys / rotary-encoder drivers.
pub const KEY_ESC: u16 = 1; // Back button below rotary dial
pub const KEY_1: u16 = 2; // Top preset 1
pub const KEY_2: u16 = 3; // Top preset 2
pub const KEY_3: u16 = 4; // Top preset 3
pub const KEY_4: u16 = 5; // Top preset 4
pub const KEY_ENTER: u16 = 28; // Rotary dial center click
pub const KEY_M: u16 = 50; // Top 5th button (Menu / Control Center / Sleep)
pub const KEY_POWER: u16 = 116; // Alternate mapping for Top 5 on some kernels
pub const KEY_BACK: u16 = 158; // Alternate mapping for Back

// Relative axis codes for rotary encoders.
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_DIAL: u16 = 0x07;
pub const REL_WHEEL: u16 = 0x08;

/// Platform-independent representation of a Linux `struct input_event` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

impl RawInputEvent {
    /// Decodes a 64-bit Linux `struct input_event` (24 bytes: `tv_sec: i64, tv_usec: i64,
    /// type: u16, code: u16, value: i32`) in little-endian byte order.
    #[allow(dead_code)]
    pub fn decode_linux_64(buf: &[u8; 24]) -> Self {
        let ev_type = u16::from_le_bytes([buf[16], buf[17]]);
        let code = u16::from_le_bytes([buf[18], buf[19]]);
        let value = i32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        Self { ev_type, code, value }
    }
}

pub fn map_keycode(code: u16) -> Option<HardwareButton> {
    match code {
        KEY_1 => Some(HardwareButton::Top1),
        KEY_2 => Some(HardwareButton::Top2),
        KEY_3 => Some(HardwareButton::Top3),
        KEY_4 => Some(HardwareButton::Top4),
        KEY_M | KEY_POWER => Some(HardwareButton::Top5),
        KEY_ENTER => Some(HardwareButton::DialClick),
        KEY_ESC | KEY_BACK => Some(HardwareButton::Back),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct InputFsmConfig {
    pub long_press: Duration,
    pub double_tap: Duration,
    pub emergency_window: Duration,
    pub emergency_presses: usize,
}

impl Default for InputFsmConfig {
    fn default() -> Self {
        Self {
            long_press: Duration::from_millis(600),
            double_tap: Duration::from_millis(320),
            emergency_window: Duration::from_secs(2),
            emergency_presses: 5,
        }
    }
}

#[derive(Debug, Clone)]
struct ButtonPressState {
    pressed_at: Instant,
    long_emitted: bool,
}

/// Pure, time-injected FSM translating raw `evdev` events into semantic `InputEvent`s.
pub struct InputFsm {
    cfg: InputFsmConfig,
    pressed: HashMap<HardwareButton, ButtonPressState>,
    last_short: HashMap<HardwareButton, Instant>,
    escape_taps: VecDeque<Instant>,
}

impl InputFsm {
    pub fn new(cfg: InputFsmConfig) -> Self {
        Self {
            cfg,
            pressed: HashMap::new(),
            last_short: HashMap::new(),
            escape_taps: VecDeque::new(),
        }
    }

    /// Processes a single raw `evdev` event at timestamp `now`, returning zero or more semantic
    /// `InputEvent`s.
    pub fn handle_raw(&mut self, raw: RawInputEvent, now: Instant) -> Vec<InputEvent> {
        let mut out = Vec::new();
        match raw.ev_type {
            EV_REL if matches!(raw.code, REL_WHEEL | REL_DIAL | REL_HWHEEL) && raw.value != 0 => {
                out.push(InputEvent::DialRotate { delta: raw.value });
            }
            EV_KEY => {
                let Some(button) = map_keycode(raw.code) else {
                    return out;
                };
                match raw.value {
                    // Key down
                    1 => {
                        self.pressed.insert(
                            button,
                            ButtonPressState {
                                pressed_at: now,
                                long_emitted: false,
                            },
                        );
                    }
                    // Key repeat (2): ignore; long-press is tracked by wall clock in `tick`.
                    2 => {
                        if let Some(st) = self.pressed.get_mut(&button) {
                            if !st.long_emitted && now.duration_since(st.pressed_at) >= self.cfg.long_press {
                                st.long_emitted = true;
                                out.push(InputEvent::Button {
                                    button,
                                    kind: PressKind::Long,
                                });
                            }
                        }
                    }
                    // Key up
                    0 => {
                        let Some(st) = self.pressed.remove(&button) else {
                            return out;
                        };
                        if st.long_emitted {
                            return out;
                        }
                        if now.duration_since(st.pressed_at) >= self.cfg.long_press {
                            out.push(InputEvent::Button {
                                button,
                                kind: PressKind::Long,
                            });
                            return out;
                        }

                        // Emergency Home escape chord: 5 rapid Back or Top5 presses.
                        if matches!(button, HardwareButton::Back | HardwareButton::Top5) {
                            self.escape_taps.push_back(now);
                            while let Some(&front) = self.escape_taps.front() {
                                if now.duration_since(front) > self.cfg.emergency_window {
                                    self.escape_taps.pop_front();
                                } else {
                                    break;
                                }
                            }
                            if self.escape_taps.len() >= self.cfg.emergency_presses {
                                self.escape_taps.clear();
                                self.last_short.remove(&button);
                                out.push(InputEvent::EmergencyHome);
                                return out;
                            }
                        }

                        // Detect double-tap vs single short press.
                        let is_double = self
                            .last_short
                            .get(&button)
                            .is_some_and(|&prev| now.duration_since(prev) <= self.cfg.double_tap);
                        if is_double {
                            self.last_short.remove(&button);
                            out.push(InputEvent::Button {
                                button,
                                kind: PressKind::Double,
                            });
                        } else {
                            self.last_short.insert(button, now);
                            out.push(InputEvent::Button {
                                button,
                                kind: PressKind::Short,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        out
    }

    /// Periodic timer tick (e.g. every 50ms) so held buttons fire `PressKind::Long` immediately
    /// at the threshold without waiting for key release or kernel autorepeat.
    pub fn tick(&mut self, now: Instant) -> Vec<InputEvent> {
        let mut out = Vec::new();
        for (&button, st) in &mut self.pressed {
            if !st.long_emitted && now.duration_since(st.pressed_at) >= self.cfg.long_press {
                st.long_emitted = true;
                out.push(InputEvent::Button {
                    button,
                    kind: PressKind::Long,
                });
            }
        }
        out
    }
}

/// Spawns the `/dev/input/event*` listener on Linux. On non-Linux hosts it logs once and exits.
pub fn spawn_evdev_listener<F>(on_event: F)
where
    F: Fn(InputEvent) + Send + Sync + 'static,
{
    #[cfg(target_os = "linux")]
    {
        linux::spawn(on_event);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = on_event;
        tracing::info!("Raw evdev input driver inactive on non-Linux host");
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{self, File};
    use std::io::Read;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use superbird_protocol::InputEvent;
    use tokio::sync::mpsc;
    use tracing::{info, warn};

    use super::{InputFsm, InputFsmConfig, RawInputEvent};

    pub fn spawn<F>(on_event: F)
    where
        F: Fn(InputEvent) + Send + Sync + 'static,
    {
        let on_event = Arc::new(on_event);
        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<RawInputEvent>();

        let devices = discover_evdev_paths();
        if devices.is_empty() {
            warn!("No /dev/input/event* devices found; hardware buttons unavailable");
        } else {
            info!(count = devices.len(), ?devices, "Starting raw evdev readers");
            for path in devices {
                let tx = raw_tx.clone();
                std::thread::Builder::new()
                    .name(format!(
                        "evdev-{}",
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("dev")
                    ))
                    .spawn(move || read_device_loop(path, tx))
                    .ok();
            }
        }

        tokio::spawn(async move {
            let mut fsm = InputFsm::new(InputFsmConfig::default());
            let mut tick = tokio::time::interval(Duration::from_millis(50));
            loop {
                tokio::select! {
                    Some(raw) = raw_rx.recv() => {
                        for ev in fsm.handle_raw(raw, Instant::now()) {
                            on_event(ev);
                        }
                    }
                    _ = tick.tick() => {
                        for ev in fsm.tick(Instant::now()) {
                            on_event(ev);
                        }
                    }
                }
            }
        });
    }

    fn discover_evdev_paths() -> Vec<PathBuf> {
        if let Ok(explicit) = std::env::var("SUPERBIRD_EVDEV_DEVICES") {
            return explicit
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        let mut paths = Vec::new();
        if let Ok(entries) = fs::read_dir("/dev/input") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("event") {
                    paths.push(entry.path());
                }
            }
        }
        paths.sort();
        paths
    }

    fn read_device_loop(path: PathBuf, tx: mpsc::UnboundedSender<RawInputEvent>) {
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                warn!(path = %path.display(), %err, "Cannot open evdev device");
                return;
            }
        };
        let mut buf = [0u8; 24];
        loop {
            match file.read_exact(&mut buf) {
                Ok(()) => {
                    let ev = RawInputEvent::decode_linux_64(&buf);
                    if tx.send(ev).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    warn!(path = %path.display(), %err, "evdev read ended");
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u16, value: i32) -> RawInputEvent {
        RawInputEvent {
            ev_type: EV_KEY,
            code,
            value,
        }
    }

    #[test]
    fn decodes_linux_64bit_input_event() {
        let mut raw = [0u8; 24];
        raw[16..18].copy_from_slice(&EV_REL.to_le_bytes());
        raw[18..20].copy_from_slice(&REL_WHEEL.to_le_bytes());
        raw[20..24].copy_from_slice(&(-1i32).to_le_bytes());
        assert_eq!(
            RawInputEvent::decode_linux_64(&raw),
            RawInputEvent {
                ev_type: EV_REL,
                code: REL_WHEEL,
                value: -1
            }
        );
    }

    #[test]
    fn detects_short_long_and_dial_rotation() {
        let mut fsm = InputFsm::new(InputFsmConfig::default());
        let t0 = Instant::now();

        // Rotary dial ticks
        assert_eq!(
            fsm.handle_raw(RawInputEvent { ev_type: EV_REL, code: REL_WHEEL, value: 1 }, t0),
            vec![InputEvent::DialRotate { delta: 1 }]
        );

        // Short press on Top1
        assert!(fsm.handle_raw(key(KEY_1, 1), t0).is_empty());
        assert_eq!(
            fsm.handle_raw(key(KEY_1, 0), t0 + Duration::from_millis(120)),
            vec![InputEvent::Button {
                button: HardwareButton::Top1,
                kind: PressKind::Short
            }]
        );

        // Long press on DialClick fires on tick and does NOT re-fire Short on release
        let t1 = t0 + Duration::from_secs(2);
        assert!(fsm.handle_raw(key(KEY_ENTER, 1), t1).is_empty());
        assert!(fsm.tick(t1 + Duration::from_millis(400)).is_empty());
        assert_eq!(
            fsm.tick(t1 + Duration::from_millis(650)),
            vec![InputEvent::Button {
                button: HardwareButton::DialClick,
                kind: PressKind::Long
            }]
        );
        assert!(fsm.handle_raw(key(KEY_ENTER, 0), t1 + Duration::from_millis(800)).is_empty());
    }

    #[test]
    fn detects_five_press_emergency_home_chord() {
        let mut fsm = InputFsm::new(InputFsmConfig::default());
        let t0 = Instant::now();
        let mut emitted = Vec::new();
        for i in 0..5 {
            let down = t0 + Duration::from_millis(i * 150);
            let up = down + Duration::from_millis(50);
            emitted.extend(fsm.handle_raw(key(KEY_ESC, 1), down));
            emitted.extend(fsm.handle_raw(key(KEY_ESC, 0), up));
        }
        assert_eq!(emitted.last(), Some(&InputEvent::EmergencyHome));
    }
}
