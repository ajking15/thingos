//! Linux `/sys/class/backlight/*` display & backlight controller with smooth animated
//! brightness transitions and inactivity auto-dim / auto-sleep timeouts.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Hardware abstraction for writing backlight brightness & power state.
pub trait BacklightBackend: Send + Sync {
    fn name(&self) -> &str;
    fn max_brightness(&self) -> u32;
    fn write_raw_brightness(&self, value: u32) -> std::io::Result<()>;
    fn set_power_off(&self, off: bool) -> std::io::Result<()>;
}

/// Real Linux `/sys/class/backlight/<device>` backend.
pub struct SysfsBacklight {
    dir: PathBuf,
    name: String,
    max: u32,
}

impl SysfsBacklight {
    pub fn discover() -> Option<Self> {
        if let Ok(explicit) = std::env::var("SUPERBIRD_BACKLIGHT_DIR") {
            return Self::open(PathBuf::from(explicit));
        }
        let base = Path::new("/sys/class/backlight");
        let entries = fs::read_dir(base).ok()?;
        for entry in entries.flatten() {
            if let Some(bl) = Self::open(entry.path()) {
                return Some(bl);
            }
        }
        None
    }

    pub fn open(dir: PathBuf) -> Option<Self> {
        let max_raw = fs::read_to_string(dir.join("max_brightness")).ok()?;
        let max = max_raw.trim().parse::<u32>().ok().filter(|&m| m > 0)?;
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("backlight")
            .to_string();
        Some(Self { dir, name, max })
    }
}

impl BacklightBackend for SysfsBacklight {
    fn name(&self) -> &str {
        &self.name
    }

    fn max_brightness(&self) -> u32 {
        self.max
    }

    fn write_raw_brightness(&self, value: u32) -> std::io::Result<()> {
        fs::write(self.dir.join("brightness"), value.min(self.max).to_string())
    }

    fn set_power_off(&self, off: bool) -> std::io::Result<()> {
        let bl_power = self.dir.join("bl_power");
        if bl_power.exists() {
            // Linux FB_BLANK_UNBLANK = 0, FB_BLANK_POWERDOWN = 4.
            fs::write(bl_power, if off { "4" } else { "0" })?;
        }
        Ok(())
    }
}

/// No-op backend for macOS / headless host development.
pub struct VirtualBacklight;

impl BacklightBackend for VirtualBacklight {
    fn name(&self) -> &str {
        "virtual"
    }

    fn max_brightness(&self) -> u32 {
        255
    }

    fn write_raw_brightness(&self, _value: u32) -> std::io::Result<()> {
        Ok(())
    }

    fn set_power_off(&self, _off: bool) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayPowerState {
    Active,
    Dimmed,
    Asleep,
}

#[derive(Debug, Clone)]
pub struct DisplayConfig {
    pub dim_after: Option<Duration>,
    pub sleep_after: Option<Duration>,
    pub dim_brightness_pct: u8,
    pub transition_steps: u8,
    pub transition_step_delay: Duration,
}

impl DisplayConfig {
    pub fn from_env() -> Self {
        let dim_secs = std::env::var("SUPERBIRD_DIM_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(60);
        let sleep_secs = std::env::var("SUPERBIRD_SLEEP_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(180);
        Self {
            dim_after: (dim_secs > 0).then(|| Duration::from_secs(dim_secs)),
            sleep_after: (sleep_secs > 0).then(|| Duration::from_secs(sleep_secs)),
            dim_brightness_pct: 20,
            transition_steps: 10,
            transition_step_delay: Duration::from_millis(16),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DisplayStatus {
    pub backend: String,
    pub state: DisplayPowerState,
    pub user_brightness_pct: u8,
    pub current_brightness_pct: u8,
}

struct Inner {
    user_pct: u8,
    current_pct: u8,
    power: DisplayPowerState,
    last_activity: Instant,
}

pub struct DisplayController {
    backend: Arc<dyn BacklightBackend>,
    cfg: DisplayConfig,
    inner: Mutex<Inner>,
    /// Mirrors `power == Asleep` for synchronous readers (status snapshots).
    asleep: std::sync::atomic::AtomicBool,
}

impl DisplayController {
    pub fn new(backend: Arc<dyn BacklightBackend>, cfg: DisplayConfig, initial_pct: u8) -> Arc<Self> {
        let pct = initial_pct.clamp(10, 100);
        let _ = backend.set_power_off(false);
        let _ = backend.write_raw_brightness(pct_to_raw(pct, backend.max_brightness()));
        info!(
            backend = backend.name(),
            max = backend.max_brightness(),
            pct,
            "Display backlight initialized"
        );
        Arc::new(Self {
            backend,
            cfg,
            inner: Mutex::new(Inner {
                user_pct: pct,
                current_pct: pct,
                power: DisplayPowerState::Active,
                last_activity: Instant::now(),
            }),
            asleep: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// True while the backlight is off (`sleep()` until the next `wake()` / brightness change).
    pub fn is_asleep(&self) -> bool {
        self.asleep.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn discover_default(initial_pct: u8) -> Arc<Self> {
        let backend: Arc<dyn BacklightBackend> = match SysfsBacklight::discover() {
            Some(sysfs) => Arc::new(sysfs),
            None => Arc::new(VirtualBacklight),
        };
        Self::new(backend, DisplayConfig::from_env(), initial_pct)
    }

    /// Spawns the background inactivity watchdog that smoothly dims and sleeps the display.
    pub fn spawn_idle_watchdog<F>(self: &Arc<Self>, on_change: F)
    where
        F: Fn(DisplayPowerState, u8) + Send + Sync + 'static,
    {
        let ctrl = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                if let Some((state, pct)) = ctrl.check_idle(Instant::now()).await {
                    on_change(state, pct);
                }
            }
        });
    }

    pub async fn status(&self) -> DisplayStatus {
        let g = self.inner.lock().await;
        DisplayStatus {
            backend: self.backend.name().to_string(),
            state: g.power,
            user_brightness_pct: g.user_pct,
            current_brightness_pct: g.current_pct,
        }
    }

    /// Sets the user-requested brightness (10..=100%) with a smooth ramp and wakes the screen.
    pub async fn set_brightness(&self, pct: u8) -> u8 {
        let target = pct.clamp(10, 100);
        let from = {
            let mut g = self.inner.lock().await;
            g.user_pct = target;
            g.power = DisplayPowerState::Active;
            self.asleep.store(false, std::sync::atomic::Ordering::Relaxed);
            g.last_activity = Instant::now();
            g.current_pct
        };
        let _ = self.backend.set_power_off(false);
        self.ramp(from, target).await;
        target
    }

    /// Smoothly fades the backlight to 0 and powers off `bl_power`.
    pub async fn sleep(&self) {
        let from = {
            let mut g = self.inner.lock().await;
            if g.power == DisplayPowerState::Asleep {
                return;
            }
            g.power = DisplayPowerState::Asleep;
            self.asleep.store(true, std::sync::atomic::Ordering::Relaxed);
            g.current_pct
        };
        info!("Putting display to sleep");
        self.ramp(from, 0).await;
        if let Err(err) = self.backend.set_power_off(true) {
            warn!(%err, "Failed setting bl_power=4");
        }
    }

    /// Wakes the display and smoothly restores the user's brightness.
    /// Returns `true` if the screen was asleep or dimmed before waking.
    pub async fn wake(&self) -> bool {
        let (was_inactive, from, target) = {
            let mut g = self.inner.lock().await;
            g.last_activity = Instant::now();
            let inactive = g.power != DisplayPowerState::Active;
            g.power = DisplayPowerState::Active;
            self.asleep.store(false, std::sync::atomic::Ordering::Relaxed);
            (inactive, g.current_pct, g.user_pct)
        };
        if was_inactive {
            info!(target, "Waking display");
            let _ = self.backend.set_power_off(false);
            self.ramp(from, target).await;
        }
        was_inactive
    }

    /// Evaluates idle timeouts against `now`. Returns `Some((new_state, current_pct))` on transition.
    pub async fn check_idle(&self, now: Instant) -> Option<(DisplayPowerState, u8)> {
        let (idle, power, user_pct, current_pct) = {
            let g = self.inner.lock().await;
            (
                now.saturating_duration_since(g.last_activity),
                g.power,
                g.user_pct,
                g.current_pct,
            )
        };

        if let Some(sleep_after) = self.cfg.sleep_after {
            if idle >= sleep_after && power != DisplayPowerState::Asleep {
                self.sleep().await;
                return Some((DisplayPowerState::Asleep, 0));
            }
        }

        if let Some(dim_after) = self.cfg.dim_after {
            if idle >= dim_after && power == DisplayPowerState::Active {
                let dim_pct = user_pct.min(self.cfg.dim_brightness_pct);
                {
                    let mut g = self.inner.lock().await;
                    g.power = DisplayPowerState::Dimmed;
                }
                debug!(dim_pct, "Auto-dimming display due to inactivity");
                self.ramp(current_pct, dim_pct).await;
                return Some((DisplayPowerState::Dimmed, dim_pct));
            }
        }

        None
    }

    async fn ramp(&self, from_pct: u8, to_pct: u8) {
        let steps = self.cfg.transition_steps.max(1);
        let max = self.backend.max_brightness();
        if from_pct == to_pct {
            let _ = self.backend.write_raw_brightness(pct_to_raw(to_pct, max));
            self.inner.lock().await.current_pct = to_pct;
            return;
        }
        for step in 1..=steps {
            let frac = step as f32 / steps as f32;
            let pct = (from_pct as f32 + (to_pct as f32 - from_pct as f32) * frac).round() as u8;
            if let Err(err) = self.backend.write_raw_brightness(pct_to_raw(pct, max)) {
                warn!(%err, "Failed writing backlight brightness");
                break;
            }
            self.inner.lock().await.current_pct = pct;
            if step < steps && !self.cfg.transition_step_delay.is_zero() {
                tokio::time::sleep(self.cfg.transition_step_delay).await;
            }
        }
    }
}

pub fn pct_to_raw(pct: u8, max: u32) -> u32 {
    if pct == 0 {
        return 0;
    }
    let clamped = pct.min(100) as u32;
    ((clamped * max + 50) / 100).clamp(1, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct MockBacklight {
        writes: StdMutex<Vec<u32>>,
        powered_off: StdMutex<bool>,
    }

    impl MockBacklight {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                writes: StdMutex::new(Vec::new()),
                powered_off: StdMutex::new(false),
            })
        }
    }

    impl BacklightBackend for MockBacklight {
        fn name(&self) -> &str {
            "mock"
        }
        fn max_brightness(&self) -> u32 {
            255
        }
        fn write_raw_brightness(&self, value: u32) -> std::io::Result<()> {
            self.writes.lock().unwrap().push(value);
            Ok(())
        }
        fn set_power_off(&self, off: bool) -> std::io::Result<()> {
            *self.powered_off.lock().unwrap() = off;
            Ok(())
        }
    }

    #[tokio::test]
    async fn ramps_smoothly_and_handles_idle_dim_sleep_wake() {
        let mock = MockBacklight::new();
        let cfg = DisplayConfig {
            dim_after: Some(Duration::from_secs(10)),
            sleep_after: Some(Duration::from_secs(30)),
            dim_brightness_pct: 20,
            transition_steps: 4,
            transition_step_delay: Duration::ZERO,
        };
        let ctrl = DisplayController::new(mock.clone(), cfg, 80);
        let t0 = Instant::now();

        // Dim after 10s
        let res = ctrl.check_idle(t0 + Duration::from_secs(12)).await;
        assert_eq!(res, Some((DisplayPowerState::Dimmed, 20)));
        assert!(!*mock.powered_off.lock().unwrap());

        // Sleep after 30s
        let res = ctrl.check_idle(t0 + Duration::from_secs(35)).await;
        assert_eq!(res, Some((DisplayPowerState::Asleep, 0)));
        assert!(*mock.powered_off.lock().unwrap());
        assert!(ctrl.is_asleep());
        assert_eq!(mock.writes.lock().unwrap().last().copied(), Some(0));

        // Wake restores user brightness (80%)
        assert!(ctrl.wake().await);
        assert!(!*mock.powered_off.lock().unwrap());
        assert!(!ctrl.is_asleep());
        assert_eq!(ctrl.status().await.current_brightness_pct, 80);
        assert_eq!(mock.writes.lock().unwrap().last().copied(), Some(pct_to_raw(80, 255)));
    }
}
