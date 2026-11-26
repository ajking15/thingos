//! Linux PSI (`/proc/pressure/memory`) and `/proc/meminfo` memory watchdog.
//!
//! Polls every second on the 512 MB Car Thing. If available RAM drops below `evict_frozen_mb`
//! (default 110 MB) or PSI memory stall pressure spikes, it evicts a frozen `app-runtime.slice`
//! proactively — before the kernel OOM-killer ever touches `superbirdd` (`OOMScoreAdjust=-900`)
//! or `superbird-shell` (`OOMScoreAdjust=-500`).

use std::fs;
use std::time::Duration;

use serde::Serialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct PsiMetric {
    pub avg10: f32,
    pub avg60: f32,
    pub avg300: f32,
    pub total_us: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct MemoryPressure {
    pub some: PsiMetric,
    pub full: PsiMetric,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MemInfo {
    pub total_mb: u32,
    pub available_mb: u32,
    pub used_mb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    None,
    EvictFrozenApp,
    EvictAnyApp,
}

#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// Available RAM threshold below which a frozen app in `app-runtime.slice` is evicted.
    pub evict_frozen_mb: u32,
    /// Critical available RAM threshold below which even an active foreground app is evicted.
    pub evict_active_mb: u32,
    /// PSI `some avg10` percentage threshold to evict a frozen app.
    pub psi_some_evict_pct: f32,
    /// PSI `full avg10` percentage threshold to evict any app immediately.
    pub psi_full_critical_pct: f32,
    pub poll_interval: Duration,
}

impl WatchdogConfig {
    pub fn from_env() -> Self {
        let evict_frozen_mb = std::env::var("SUPERBIRD_MEM_EVICT_MB")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(110);
        let evict_active_mb = std::env::var("SUPERBIRD_MEM_CRITICAL_MB")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(65);
        Self {
            evict_frozen_mb,
            evict_active_mb,
            psi_some_evict_pct: 20.0,
            psi_full_critical_pct: 10.0,
            poll_interval: Duration::from_secs(1),
        }
    }

    pub fn evaluate(&self, mem: Option<MemInfo>, psi: Option<MemoryPressure>) -> WatchdogAction {
        let critical_ram = mem.is_some_and(|m| m.available_mb < self.evict_active_mb);
        let critical_psi = psi.is_some_and(|p| p.full.avg10 >= self.psi_full_critical_pct);
        if critical_ram || critical_psi {
            return WatchdogAction::EvictAnyApp;
        }

        let low_ram = mem.is_some_and(|m| m.available_mb < self.evict_frozen_mb);
        let elevated_psi = psi.is_some_and(|p| p.some.avg10 >= self.psi_some_evict_pct);
        if low_ram || elevated_psi {
            return WatchdogAction::EvictFrozenApp;
        }

        WatchdogAction::None
    }
}

/// Parses Linux `/proc/pressure/memory` text into `MemoryPressure`.
pub fn parse_psi_memory(raw: &str) -> Option<MemoryPressure> {
    let mut out = MemoryPressure::default();
    let mut found = false;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else { continue };
        let mut metric = PsiMetric::default();
        for kv in parts {
            let Some((k, v)) = kv.split_once('=') else { continue };
            match k {
                "avg10" => metric.avg10 = v.parse().unwrap_or(0.0),
                "avg60" => metric.avg60 = v.parse().unwrap_or(0.0),
                "avg300" => metric.avg300 = v.parse().unwrap_or(0.0),
                "total" => metric.total_us = v.parse().unwrap_or(0),
                _ => {}
            }
        }
        match kind {
            "some" => {
                out.some = metric;
                found = true;
            }
            "full" => {
                out.full = metric;
                found = true;
            }
            _ => {}
        }
    }
    found.then_some(out)
}

/// Parses Linux `/proc/meminfo` (`MemTotal` and `MemAvailable`, falling back to `MemFree`).
pub fn parse_meminfo(raw: &str) -> Option<MemInfo> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    let mut free_kb: Option<u64> = None;

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        match key {
            "MemTotal:" => total_kb = Some(val),
            "MemAvailable:" => avail_kb = Some(val),
            "MemFree:" => free_kb = Some(val),
            _ => {}
        }
    }

    let total = total_kb?;
    let avail = avail_kb.or(free_kb)?;
    let total_mb = (total / 1024) as u32;
    let available_mb = (avail / 1024) as u32;
    let used_mb = total_mb.saturating_sub(available_mb);
    Some(MemInfo {
        total_mb,
        available_mb,
        used_mb,
    })
}

pub fn read_proc_psi() -> Option<MemoryPressure> {
    let raw = fs::read_to_string("/proc/pressure/memory").ok()?;
    parse_psi_memory(&raw)
}

pub fn read_proc_meminfo() -> Option<MemInfo> {
    let raw = fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo(&raw)
}

/// Memory charged to each ThingOS cgroup v2 slice, in MiB (0 when unavailable).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SliceMemory {
    pub daemon_mb: u32,
    pub shell_mb: u32,
    pub app_mb: u32,
}

/// Parses a cgroup v2 `memory.current` value (bytes) into MiB.
fn parse_memory_current(raw: &str) -> Option<u32> {
    let bytes: u64 = raw.trim().parse().ok()?;
    Some((bytes / (1024 * 1024)) as u32)
}

fn slice_mb(root: &std::path::Path, slice: &str) -> u32 {
    fs::read_to_string(root.join(slice).join("memory.current"))
        .ok()
        .and_then(|raw| parse_memory_current(&raw))
        .unwrap_or(0)
}

/// Reads the daemon, shell and app slices under `root` (normally `/sys/fs/cgroup`).
pub fn read_slice_memory_at(root: &std::path::Path) -> SliceMemory {
    SliceMemory {
        daemon_mb: slice_mb(root, "system-daemon.slice"),
        shell_mb: slice_mb(root, "thingos-shell.slice"),
        app_mb: slice_mb(root, "app-runtime.slice"),
    }
}

pub fn read_slice_memory() -> SliceMemory {
    read_slice_memory_at(std::path::Path::new("/sys/fs/cgroup"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_psi_and_meminfo() {
        let psi_raw = "\
some avg10=12.50 avg60=4.20 avg300=1.00 total=987654\n\
full avg10=2.75 avg60=0.50 avg300=0.10 total=123456\n";
        let psi = parse_psi_memory(psi_raw).unwrap();
        assert_eq!(psi.some.avg10, 12.5);
        assert_eq!(psi.some.total_us, 987654);
        assert_eq!(psi.full.avg10, 2.75);

        let mem_raw = "\
MemTotal:         524288 kB\n\
MemFree:           61440 kB\n\
MemAvailable:     102400 kB\n";
        let mem = parse_meminfo(mem_raw).unwrap();
        assert_eq!(mem.total_mb, 512);
        assert_eq!(mem.available_mb, 100);
        assert_eq!(mem.used_mb, 412);
    }

    #[test]
    fn watchdog_triggers_eviction_at_thresholds() {
        let cfg = WatchdogConfig {
            evict_frozen_mb: 110,
            evict_active_mb: 65,
            psi_some_evict_pct: 20.0,
            psi_full_critical_pct: 10.0,
            poll_interval: Duration::from_secs(1),
        };

        let healthy = MemInfo { total_mb: 512, available_mb: 220, used_mb: 292 };
        let low = MemInfo { total_mb: 512, available_mb: 104, used_mb: 408 };
        let critical = MemInfo { total_mb: 512, available_mb: 58, used_mb: 454 };

        assert_eq!(cfg.evaluate(Some(healthy), None), WatchdogAction::None);
        assert_eq!(cfg.evaluate(Some(low), None), WatchdogAction::EvictFrozenApp);
        assert_eq!(cfg.evaluate(Some(critical), None), WatchdogAction::EvictAnyApp);

        let high_psi = MemoryPressure {
            some: PsiMetric { avg10: 25.0, ..Default::default() },
            full: PsiMetric::default(),
        };
        assert_eq!(cfg.evaluate(Some(healthy), Some(high_psi)), WatchdogAction::EvictFrozenApp);

        let critical_psi = MemoryPressure {
            some: PsiMetric { avg10: 40.0, ..Default::default() },
            full: PsiMetric { avg10: 12.0, ..Default::default() },
        };
        assert_eq!(cfg.evaluate(Some(healthy), Some(critical_psi)), WatchdogAction::EvictAnyApp);
    }

    #[test]
    fn reads_slice_memory_current() {
        assert_eq!(parse_memory_current("52428800\n"), Some(50));
        assert_eq!(parse_memory_current("max"), None);

        let root = std::env::temp_dir().join(format!("thingos-cg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (slice, bytes) in [("system-daemon.slice", 20u64 << 20), ("thingos-shell.slice", 48u64 << 20)] {
            fs::create_dir_all(root.join(slice)).unwrap();
            fs::write(root.join(slice).join("memory.current"), bytes.to_string()).unwrap();
        }
        let m = read_slice_memory_at(&root);
        assert_eq!(m, SliceMemory { daemon_mb: 20, shell_mb: 48, app_mb: 0 });
        fs::remove_dir_all(&root).unwrap();
    }
}
