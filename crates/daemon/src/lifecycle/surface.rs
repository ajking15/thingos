//! Wayland surface visibility & focus controller for switching instantaneously between
//! `superbird-shell` (homescreen) and `superbird-webview` (active web app).
//!
//! On the Car Thing (Weston kiosk-shell / DRM-KMS + Panfrost), `superbird-shell` stays mapped
//! full-screen at 800x480 while `superbird-webview` is raised on top when an app is active and
//! hidden immediately before `cgroup.freeze` is written.

use std::path::PathBuf;
use std::time::Instant;

use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveSurface {
    Shell,
    WebView,
}

#[derive(Debug, Clone)]
pub struct SurfaceController {
    /// Optional external compositor hook binary/script invoked as `<hook> <show-shell|show-webview>`.
    ctl_bin: Option<PathBuf>,
    current: ActiveSurface,
}

impl SurfaceController {
    pub fn from_env() -> Self {
        let ctl_bin = std::env::var("SUPERBIRD_SURFACE_CTL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let default = PathBuf::from("/usr/bin/superbird-surface-ctl");
                default.is_file().then_some(default)
            });
        Self {
            ctl_bin,
            current: ActiveSurface::Shell,
        }
    }

    #[allow(dead_code)]
    pub fn current(&self) -> ActiveSurface {
        self.current
    }

    /// Raises `superbird-webview` to the foreground (called on launch and thaw/resume).
    pub async fn focus_webview(&mut self) {
        let started = Instant::now();
        self.current = ActiveSurface::WebView;
        self.invoke("show-webview").await;
        info!(elapsed_ms = started.elapsed().as_millis(), "Switched surface -> superbird-webview");
    }

    /// Hides `superbird-webview` and returns input/display focus to `superbird-shell`.
    /// Must be called *before* writing `1` to `cgroup.freeze` so the compositor unmaps the
    /// WebView cleanly without waiting on a frozen client.
    pub async fn focus_shell(&mut self) {
        let started = Instant::now();
        self.current = ActiveSurface::Shell;
        self.invoke("show-shell").await;
        info!(elapsed_ms = started.elapsed().as_millis(), "Switched surface -> superbird-shell");
    }

    async fn invoke(&self, verb: &str) {
        #[cfg(target_os = "linux")]
        {
            if let Some(bin) = &self.ctl_bin {
                match tokio::process::Command::new(bin).arg(verb).status().await {
                    Ok(st) if st.success() => debug!(verb, "Surface control hook succeeded"),
                    Ok(st) => warn!(verb, code = ?st.code(), "Surface control hook returned non-zero"),
                    Err(err) => warn!(verb, %err, "Failed running surface control hook"),
                }
            } else {
                // Fallback: signal superbird-active-app.service (SIGUSR1 = hide, SIGUSR2 = show).
                let sig = if verb == "show-shell" { "SIGUSR1" } else { "SIGUSR2" };
                let _ = tokio::process::Command::new("systemctl")
                    .args(["kill", "-s", sig, "superbird-active-app.service"])
                    .status()
                    .await;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&self.ctl_bin, verb);
            debug!(verb, "Host dev mode: simulated Wayland surface switch");
        }
    }
}
