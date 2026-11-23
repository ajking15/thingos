use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use tracing::{info, warn};
use uuid::Uuid;

use crate::lifecycle::surface::{ActiveSurface, SurfaceController};

/// Manages the single-active-app lifecycle inside `app-runtime.slice` (cgroup v2).
///
/// Guarantees that at most one WebView runtime (`superbird-webview`, WPE WebKit / Chromium)
/// runs inside `app-runtime.slice` (`MemoryHigh=200M`, `MemoryMax=240M`). Pressing Back hides
/// the WebView surface, restores focus to `superbird-shell`, and writes `1` to `cgroup.freeze`
/// so the backgrounded app holds 0% CPU while remaining warm for sub-200 ms resume.
pub struct AppLifecycleManager {
    slice_path: PathBuf,
    webview_bin: PathBuf,
    wayland_display: String,
    xdg_runtime_dir: String,
    active_app: Option<Uuid>,
    frozen: bool,
    surface: SurfaceController,
}

impl AppLifecycleManager {
    pub fn new() -> Self {
        Self {
            slice_path: PathBuf::from(
                std::env::var("SUPERBIRD_APP_SLICE_PATH")
                    .unwrap_or_else(|_| "/sys/fs/cgroup/app-runtime.slice".into()),
            ),
            webview_bin: PathBuf::from(
                std::env::var("SUPERBIRD_WEBVIEW_BIN")
                    .unwrap_or_else(|_| "/usr/bin/superbird-webview".into()),
            ),
            wayland_display: std::env::var("WAYLAND_DISPLAY")
                .unwrap_or_else(|_| "wayland-0".into()),
            xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR")
                .unwrap_or_else(|_| "/run/superbird".into()),
            active_app: None,
            frozen: false,
            surface: SurfaceController::from_env(),
        }
    }

    pub fn active_app(&self) -> Option<Uuid> {
        self.active_app
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    #[allow(dead_code)]
    pub fn active_surface(&self) -> ActiveSurface {
        self.surface.current()
    }

    pub async fn launch_or_resume(&mut self, app_id: Uuid, entry_url: &str) -> Result<()> {
        let started = Instant::now();
        if self.active_app == Some(app_id) && self.frozen {
            info!(%app_id, "Resuming frozen app in app-runtime.slice");
            self.set_freeze(false).await?;
            self.surface.focus_webview().await;
            info!(
                %app_id,
                resume_ms = started.elapsed().as_millis(),
                "Warm app resume complete"
            );
            return Ok(());
        }

        if let Some(prev) = self.active_app {
            if prev != app_id {
                info!(%prev, "Evicting previous active app to preserve 512MB RAM budget");
                self.evict_active().await?;
            } else {
                // Already active and unfrozen; just ensure surface is focused.
                self.surface.focus_webview().await;
                return Ok(());
            }
        }

        info!(%app_id, %entry_url, "Launching superbird-webview inside app-runtime.slice");
        #[cfg(target_os = "linux")]
        {
            use anyhow::Context;
            let _ = tokio::process::Command::new("systemd-run")
                .args([
                    "--slice=app-runtime.slice",
                    "--unit=superbird-active-app.service",
                    "--collect",
                    "--setenv",
                    &format!("WAYLAND_DISPLAY={}", self.wayland_display),
                    "--setenv",
                    &format!("XDG_RUNTIME_DIR={}", self.xdg_runtime_dir),
                    "--setenv",
                    &format!("SUPERBIRD_APP_ID={app_id}"),
                ])
                .arg(&self.webview_bin)
                .arg(entry_url)
                .spawn()
                .context("failed to spawn superbird-webview inside app-runtime.slice")?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&self.webview_bin, &self.wayland_display, &self.xdg_runtime_dir);
        }

        self.active_app = Some(app_id);
        self.frozen = false;
        self.surface.focus_webview().await;
        Ok(())
    }

    /// Hides the WebView surface, returns focus to `superbird-shell`, and freezes
    /// `app-runtime.slice` (`cgroup.freeze = 1`) so the app holds 0% CPU while staying warm.
    pub async fn freeze_active(&mut self) -> Result<()> {
        if self.active_app.is_some() && !self.frozen {
            self.surface.focus_shell().await;
            self.set_freeze(true).await?;
        }
        Ok(())
    }

    pub async fn evict_active(&mut self) -> Result<()> {
        if let Some(app_id) = self.active_app.take() {
            info!(%app_id, "Evicting active app in app-runtime.slice");
            self.surface.focus_shell().await;
            // Thaw first so SIGTERM is delivered immediately instead of hanging in frozen state.
            if self.frozen {
                let _ = self.set_freeze(false).await;
            }
            #[cfg(target_os = "linux")]
            {
                let _ = tokio::process::Command::new("systemctl")
                    .args(["stop", "superbird-active-app.service"])
                    .status()
                    .await;
            }
            self.frozen = false;
        }
        Ok(())
    }

    async fn set_freeze(&mut self, freeze: bool) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            use anyhow::Context;
            let freeze_file = self.slice_path.join("cgroup.freeze");
            if freeze_file.exists() {
                tokio::fs::write(&freeze_file, if freeze { b"1" } else { b"0" })
                    .await
                    .with_context(|| format!("failed writing {}", freeze_file.display()))?;
            } else {
                warn!(path = %freeze_file.display(), "cgroup.freeze not available");
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self.slice_path;
            warn!(freeze, "Host dev mode: simulated cgroup.freeze toggle");
        }
        self.frozen = freeze;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn launch_freeze_resume_and_evict_cycle() {
        let mut mgr = AppLifecycleManager::new();
        let app_a = Uuid::now_v7();
        let app_b = Uuid::now_v7();

        assert_eq!(mgr.active_surface(), ActiveSurface::Shell);
        mgr.launch_or_resume(app_a, "http://127.0.0.1:8892/apps/a/app/index.html")
            .await
            .unwrap();
        assert_eq!(mgr.active_app(), Some(app_a));
        assert!(!mgr.is_frozen());
        assert_eq!(mgr.active_surface(), ActiveSurface::WebView);

        // Back button: hide surface & freeze
        mgr.freeze_active().await.unwrap();
        assert!(mgr.is_frozen());
        assert_eq!(mgr.active_surface(), ActiveSurface::Shell);

        // Re-launching same app thaws & raises WebView
        mgr.launch_or_resume(app_a, "http://127.0.0.1:8892/apps/a/app/index.html")
            .await
            .unwrap();
        assert!(!mgr.is_frozen());
        assert_eq!(mgr.active_surface(), ActiveSurface::WebView);

        // Launching a second app evicts the first
        mgr.launch_or_resume(app_b, "http://127.0.0.1:8892/apps/b/app/index.html")
            .await
            .unwrap();
        assert_eq!(mgr.active_app(), Some(app_b));
        assert!(!mgr.is_frozen());

        mgr.evict_active().await.unwrap();
        assert_eq!(mgr.active_app(), None);
        assert_eq!(mgr.active_surface(), ActiveSurface::Shell);
    }
}
