//! Shared daemon state: media/system status, the single-active-app lifecycle, and the
//! registry of homescreen widget instances rendered in QuickJS sandboxes.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use superbird_protocol::{
    AppManifest, DaemonEvent, HardwareButton, InputEvent, MediaState, PressKind, ShellCommand,
    SystemStatus, WidgetColor, WidgetNode, WidgetSize, WidgetSnapshot, WidgetTextStyle,
};
use superbird_widget_runtime::WidgetSandbox;
use tokio::sync::{broadcast, Mutex};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::cgroup::AppLifecycleManager;
use crate::hardware::display::DisplayController;
use crate::input::evdev::spawn_evdev_listener;
use crate::installer::{safe_relative, AppInstaller};
use crate::lifecycle::psi::{
    read_proc_meminfo, read_proc_psi, MemoryPressure, WatchdogAction, WatchdogConfig,
};
use crate::media::cast::CastManager;
use crate::media::spotify::SpotifyConfig;
use crate::media::{MediaBridge, MediaCommand};
use crate::ota::OtaManager;

pub const HOME_ASSISTANT_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000001";

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    /// Optional loopback-only listener for the WebView app runtime (default `127.0.0.1:8892`).
    pub app_bind_addr: Option<String>,
    pub apps_dir: PathBuf,
    /// Optional monorepo `packages/apps` dir scanned as a fallback for un-installed dev apps.
    pub dev_apps_dir: Option<PathBuf>,
    /// When set, `POST /api/apps/install` and `DELETE /api/apps/:id` require `Authorization: Bearer <token>`.
    /// Bearer token for privileged endpoints (`auth.rs`); `None` only with `SUPERBIRD_AUTH=off`.
    pub admin_token: Option<String>,
    pub max_bundle_bytes: usize,
    /// Base URL used for launching web apps (`<base>/apps/<id>/<entry>`).
    pub app_base_url: String,
}

impl Config {
    pub fn from_env() -> Self {
        let bind_addr = std::env::var("SUPERBIRD_ADDR").unwrap_or_else(|_| "127.0.0.1:8891".into());
        let app_bind_addr = match std::env::var("SUPERBIRD_APP_ADDR") {
            Ok(v) if v.is_empty() => None,
            Ok(v) => Some(v),
            Err(_) => Some("127.0.0.1:8892".into()),
        };
        let default_app_base = match &app_bind_addr {
            Some(addr) => format!("http://{addr}"),
            None => format!("http://localhost:{}", bind_addr.rsplit(':').next().unwrap_or("8891")),
        };
        let dev_apps_dir = match std::env::var("SUPERBIRD_DEV_APPS_DIR") {
            Ok(v) if v.is_empty() => None,
            Ok(v) => Some(PathBuf::from(v)),
            Err(_) => Some(PathBuf::from("./packages/apps")).filter(|p| p.is_dir()),
        };
        let apps_dir = std::env::var("SUPERBIRD_APPS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data/apps"));
        let admin_token = crate::auth::resolve(&apps_dir);
        Self {
            apps_dir,
            dev_apps_dir,
            admin_token,
            max_bundle_bytes: std::env::var("SUPERBIRD_MAX_BUNDLE_MB")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(32)
                * 1024
                * 1024,
            app_base_url: std::env::var("SUPERBIRD_APP_BASE_URL").unwrap_or(default_app_base),
            bind_addr,
            app_bind_addr,
        }
    }
}

#[derive(Clone)]
pub struct ActiveWidget {
    pub app_id: Uuid,
    pub widget_id: String,
    pub size: WidgetSize,
    pub state: serde_json::Value,
}

pub struct DaemonState {
    pub lifecycle: AppLifecycleManager,
    pub brightness_pct: u8,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    pub last_psi: Option<MemoryPressure>,
    pub media: MediaState,
    pub widgets: HashMap<String, ActiveWidget>,
    /// Current network link, refreshed by the 1 Hz watchdog.
    pub network: superbird_protocol::NetworkLink,
    /// Per-slice memory, refreshed by the 1 Hz watchdog.
    pub slices: crate::lifecycle::psi::SliceMemory,
    /// Same controller as `AppState::display`; read synchronously for `display_on`.
    pub display: Arc<DisplayController>,
    /// Live weather / next agenda item / clock text (see `today.rs`).
    pub today: crate::today::Today,
}

/// Cheaply clonable handle shared by every HTTP/WebSocket handler.
#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<Mutex<DaemonState>>,
    pub events: broadcast::Sender<DaemonEvent>,
    pub installer: Arc<AppInstaller>,
    /// Serializes installs/uninstalls so concurrent pushes cannot race on the same app dir.
    pub install_lock: Arc<Mutex<()>>,
    pub config: Arc<Config>,
    pub media_bridge: Arc<MediaBridge>,
    pub display: Arc<DisplayController>,
    pub ota: Arc<OtaManager>,
    pub cast: Arc<CastManager>,
    /// First-boot phone setup (see `onboarding.rs`).
    pub onboarding: Arc<crate::onboarding::Onboarding>,
    /// Push-to-talk voice assistant over Bluetooth hands-free (see `voice/mod.rs`).
    pub voice: Arc<crate::voice::Voice>,
    /// Settings → Bluetooth: radio on/off, scan on demand (see `hardware::bt_control`).
    pub bt: Arc<crate::hardware::bt_control::BtControl>,
    /// Wakes the weather/calendar loop for an immediate refresh (`today.rs`).
    pub today_refresh: Arc<tokio::sync::Notify>,
    /// superbirdd's public port (for QR code URLs).
    pub public_port: u16,
}

impl AppState {
    pub fn new(config: Config) -> Self {
        let (events, _) = broadcast::channel::<DaemonEvent>(256);
        let mut widgets = HashMap::new();
        widgets.insert(
            "w-home".to_string(),
            ActiveWidget {
                app_id: Uuid::parse_str(HOME_ASSISTANT_APP_ID).unwrap_or_else(|_| Uuid::nil()),
                widget_id: "room-lights".into(),
                size: WidgetSize::Medium3x1,
                state: default_widget_state(),
            },
        );
        let mem = read_proc_meminfo();
        let initial_brightness = 90;
        let display = DisplayController::discover_default(initial_brightness);
        let inner = Arc::new(Mutex::new(DaemonState {
            display: display.clone(),
            today: crate::today::Today::default(),
            lifecycle: AppLifecycleManager::new(),
            brightness_pct: initial_brightness,
            ram_used_mb: mem.map(|m| m.used_mb).unwrap_or(118),
            ram_total_mb: mem.map(|m| m.total_mb).unwrap_or(512),
            last_psi: read_proc_psi(),
            media: MediaState {
                track_title: "Midnight Horizon".into(),
                artist: "Tycho".into(),
                album: "Epoch".into(),
                artwork_path: None,
                artwork_file: None,
                is_playing: true,
                position_ms: 94_000,
                duration_ms: 248_000,
                volume_pct: 68,
            },
            widgets,
            network: crate::hardware::network::current_link(),
            slices: crate::lifecycle::psi::read_slice_memory(),
        }));
        // State lives next to an `apps` dir (/var/lib/thingos on device, ./data in host dev);
        // any other apps dir (e.g. a test temp dir) keeps it inside, never in a shared parent.
        let state_dir = crate::auth::state_dir(&config.apps_dir);
        let port = config
            .bind_addr
            .rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(8891);
        let spotify_cfg = SpotifyConfig::from_env(&state_dir, port);
        let media_bridge = MediaBridge::start(
            spotify_cfg,
            config.apps_dir.join(".artwork-cache"),
            inner.clone(),
            events.clone(),
        );
        let ota = OtaManager::discover_default();
        let cast = Arc::new(CastManager::new(config.apps_dir.join(".cast-cache")));
        let onboarding = Arc::new(crate::onboarding::Onboarding::new(&state_dir, port, events.clone()));
        let voice = crate::voice::Voice::new(events.clone());
        let bt = Arc::new(crate::hardware::bt_control::BtControl::new(&state_dir, events.clone()));
        Self {
            inner,
            events,
            installer: Arc::new(AppInstaller::new(config.apps_dir.clone())),
            install_lock: Arc::new(Mutex::new(())),
            config: Arc::new(config),
            media_bridge,
            display,
            ota,
            cast,
            onboarding,
            voice,
            bt,
            today_refresh: Arc::new(tokio::sync::Notify::new()),
            public_port: port,
        }
    }

    /// Spotify link status for the shell.
    pub async fn spotify_event(&self) -> DaemonEvent {
        let s = self.media_bridge.spotify.status().await;
        DaemonEvent::SpotifyUpdated(superbird_protocol::SpotifyLinkState {
            configured: s.configured,
            authenticated: s.authenticated,
            active_device: s.active_device,
            link_url: s.link_url,
            last_error: s.last_error,
        })
    }

    /// An app asked to run phone setup again: bring the home screen forward (pausing the
    /// app) and ask the shell to confirm on the device. Returns `false` if refused (setup
    /// already running, or asked within the last 10 s).
    pub async fn request_setup_restart(&self) -> bool {
        if !self.onboarding.request_restart().await {
            return false;
        }
        let status = {
            let mut st = self.inner.lock().await;
            let _ = st.lifecycle.freeze_active().await;
            status_of(&st, self.media_bridge.avrcp.is_connected())
        };
        self.emit(DaemonEvent::SystemStatus(status));
        self.emit(DaemonEvent::SetupRestartRequested);
        true
    }

    /// Keeps the shell's onboarding screen current (network up/down, phone paired) and, on
    /// Linux, runs the Bluetooth pairing agent and tethering (`hardware::bt_setup`).
    pub fn start_onboarding(&self) {
        #[cfg(target_os = "linux")]
        crate::hardware::bt_setup::spawn(self.clone());
        // Host dev only: `SUPERBIRD_DEV_NEARBY="iPhone,Pixel 9"` fakes the phone scan so the
        // pairing screen can be tried without Bluetooth.
        #[cfg(not(target_os = "linux"))]
        if let Ok(names) = std::env::var("SUPERBIRD_DEV_NEARBY") {
            let phones: Vec<superbird_protocol::NearbyPhone> = names
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .enumerate()
                .map(|(i, n)| superbird_protocol::NearbyPhone { address: format!("02:00:00:00:00:{i:02X}"), name: n.into() })
                .collect();
            let devices = phones
                .iter()
                .map(|p: &superbird_protocol::NearbyPhone| superbird_protocol::BluetoothDevice {
                    address: p.address.clone(),
                    name: p.name.clone(),
                    paired: false,
                    connected: false,
                    is_phone: true,
                    can_tether: false,
                    connect_failed: false,
                })
                .collect();
            let state = self.clone();
            tokio::spawn(async move {
                state.onboarding.set_nearby(phones).await;
                let powered = state.bt.user_powered().await;
                state
                    .bt
                    .update(superbird_protocol::BluetoothState { powered, scanning: true, devices, ..Default::default() })
                    .await;
            });
        }
        let state = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            let mut last_lookup: Option<std::time::Instant> = None;
            loop {
                tick.tick().await;
                let network = state.inner.lock().await.network;
                // Once online during setup, look up time zone + city to offer on the last step
                // (retried every minute until it works).
                let online = !matches!(network, superbird_protocol::NetworkLink::Offline | superbird_protocol::NetworkLink::Usb);
                if online
                    && !state.onboarding.is_done().await
                    && state.onboarding.detected().await.is_none()
                    && last_lookup.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60))
                {
                    last_lookup = Some(std::time::Instant::now());
                    match crate::geoip::detect().await {
                        Some(found) => {
                            info!(timezone = %found.timezone, place = %found.place(), "Detected location for setup");
                            state.onboarding.set_detected(found).await;
                        }
                        None => warn!("Could not detect location for setup; will retry"),
                    }
                }
                state.onboarding.publish(network).await;
            }
        });
    }

    /// Finishes setup on the device with the detected time zone and weather city.
    async fn accept_setup_suggestion(&self) {
        let Some(found) = self.onboarding.detected().await else {
            return;
        };
        if self.onboarding.is_done().await {
            return;
        }
        let mut problems = Vec::new();
        if let Err(err) = crate::onboarding::apply_timezone(&found.timezone).await {
            warn!(%err, tz = %found.timezone, "Could not set the detected time zone");
            problems.push("time zone");
        }
        if let Err(err) = crate::today::write_weather_config(&self.config.apps_dir, &found.city, found.units()) {
            warn!(%err, city = %found.city, "Could not save the detected weather city");
            problems.push("weather city");
        }
        self.today_refresh.notify_one();
        let network = self.inner.lock().await.network;
        self.onboarding.complete(network).await;
        let message = if problems.is_empty() {
            format!("All set for {}", found.place())
        } else {
            format!("Couldn't save the {}", problems.join(" or "))
        };
        self.emit(DaemonEvent::Toast { message });
    }

    /// Starts the Linux hardware drivers (evdev input FSM, backlight auto-dim/sleep watchdog,
    /// and 1 Hz PSI memory watchdog). Safe to call on macOS host dev builds.
    pub fn start_hardware_services(&self) {
        // 1. Display inactivity auto-dim & auto-sleep watchdog
        {
            let state = self.clone();
            self.display.spawn_idle_watchdog(move |_power, pct| {
                let state = state.clone();
                tokio::spawn(async move {
                    let status = {
                        let mut st = state.inner.lock().await;
                        st.brightness_pct = pct;
                        status_of(&st, state.media_bridge.avrcp.is_connected())
                    };
                    state.emit(DaemonEvent::SystemStatus(status));
                });
            });
        }

        // 2. Raw evdev hardware button & rotary dial listener
        {
            let state = self.clone();
            spawn_evdev_listener(move |ev| {
                let state = state.clone();
                tokio::spawn(async move {
                    // Any hardware input wakes the screen; if it was asleep, consume that tap.
                    let was_asleep = matches!(
                        state.display.status().await.state,
                        crate::hardware::display::DisplayPowerState::Asleep
                    );
                    if state.display.wake().await {
                        let pct = state.display.status().await.current_brightness_pct;
                        let status = {
                            let mut st = state.inner.lock().await;
                            st.brightness_pct = pct;
                            status_of(&st, state.media_bridge.avrcp.is_connected())
                        };
                        state.emit(DaemonEvent::SystemStatus(status));
                        if was_asleep {
                            return;
                        }
                    }

                    match ev {
                        InputEvent::Button {
                            button: HardwareButton::Top5,
                            kind: PressKind::Long,
                        } => {
                            state.display.sleep().await;
                            let status = {
                                let mut st = state.inner.lock().await;
                                st.brightness_pct = 0;
                                status_of(&st, state.media_bridge.avrcp.is_connected())
                            };
                            state.emit(DaemonEvent::SystemStatus(status));
                        }
                        InputEvent::Button {
                            button: HardwareButton::Back,
                            kind: PressKind::Short,
                        } => {
                            // If a WebView app is currently foregrounded, Back hides its surface,
                            // returns focus to superbird-shell, and freezes app-runtime.slice.
                            let froze = {
                                let mut st = state.inner.lock().await;
                                if st.lifecycle.active_app().is_some() && !st.lifecycle.is_frozen() {
                                    let _ = st.lifecycle.freeze_active().await;
                                    let status = status_of(&st, state.media_bridge.avrcp.is_connected());
                                    drop(st);
                                    state.emit(DaemonEvent::SystemStatus(status));
                                    true
                                } else {
                                    false
                                }
                            };
                            if !froze {
                                state.emit(DaemonEvent::Input(ev));
                            }
                        }
                        InputEvent::EmergencyHome => {
                            warn!("Emergency Home chord triggered; evicting active app");
                            let status = {
                                let mut st = state.inner.lock().await;
                                let _ = st.lifecycle.evict_active().await;
                                status_of(&st, state.media_bridge.avrcp.is_connected())
                            };
                            state.emit(DaemonEvent::SystemStatus(status));
                            state.emit(DaemonEvent::Input(InputEvent::EmergencyHome));
                            state.emit(DaemonEvent::Toast {
                                message: "Emergency Home".into(),
                            });
                        }
                        other => {
                            state.emit(DaemonEvent::Input(other));
                        }
                    }
                });
            });
        }

        // 3. 1 Hz PSI (/proc/pressure/memory) + /proc/meminfo OOM watchdog
        {
            let state = self.clone();
            let cfg = WatchdogConfig::from_env();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(cfg.poll_interval);
                loop {
                    ticker.tick().await;

                    // Network link changes (phone tether up/down, USB cable) update the top bar.
                    let link = crate::hardware::network::current_link();
                    {
                        let mut st = state.inner.lock().await;
                        if st.network != link {
                            st.network = link;
                            let status = status_of(&st, state.media_bridge.avrcp.is_connected());
                            drop(st);
                            state.emit(DaemonEvent::SystemStatus(status));
                        }
                    }

                    let mem = read_proc_meminfo();
                    let psi = read_proc_psi();
                    if mem.is_none() && psi.is_none() {
                        continue;
                    }

                    let action = cfg.evaluate(mem, psi);
                    let mut st = state.inner.lock().await;
                    if let Some(m) = mem {
                        st.ram_used_mb = m.used_mb;
                        st.ram_total_mb = m.total_mb;
                    }
                    st.slices = crate::lifecycle::psi::read_slice_memory();
                    st.last_psi = psi;

                    let mut evicted_msg: Option<&'static str> = None;
                    match action {
                        WatchdogAction::EvictFrozenApp if st.lifecycle.is_frozen() => {
                            warn!(?mem, ?psi, "Memory watchdog evicting frozen app-runtime.slice");
                            let _ = st.lifecycle.evict_active().await;
                            evicted_msg = Some("Freed RAM: evicted background app");
                        }
                        WatchdogAction::EvictAnyApp if st.lifecycle.active_app().is_some() => {
                            warn!(?mem, ?psi, "Critical memory pressure: evicting active app");
                            let _ = st.lifecycle.evict_active().await;
                            evicted_msg = Some("Low memory: closed active app");
                        }
                        _ => {}
                    }

                    if let Some(msg) = evicted_msg {
                        let status = status_of(&st, state.media_bridge.avrcp.is_connected());
                        drop(st);
                        state.emit(DaemonEvent::SystemStatus(status));
                        state.emit(DaemonEvent::Toast {
                            message: msg.into(),
                        });
                    }
                }
            });
        }
    }

    pub fn emit(&self, ev: DaemonEvent) {
        // `Err` only means there are no subscribers right now.
        let _ = self.events.send(ev);
    }

    /// Installed apps (from `apps_dir`) plus dev apps from `packages/apps/*` that are not installed.
    /// Each entry carries the directory the app's files are served from.
    pub fn discover_apps(&self) -> Vec<(PathBuf, AppManifest)> {
        let mut found: Vec<(PathBuf, AppManifest)> = Vec::new();
        if let Ok(installed) = self.installer.list_installed() {
            for m in installed {
                found.push((self.installer.app_dir(m.id), m));
            }
        }
        if let Some(dev_dir) = &self.config.dev_apps_dir {
            if let Ok(entries) = fs::read_dir(dev_dir) {
                for entry in entries.flatten() {
                    let dir = entry.path();
                    let Ok(raw) = fs::read_to_string(dir.join("manifest.json")) else {
                        continue;
                    };
                    if let Ok(manifest) = serde_json::from_str::<AppManifest>(&raw) {
                        if found.iter().all(|(_, m)| m.id != manifest.id) {
                            found.push((dir, manifest));
                        }
                    }
                }
            }
        }
        found
    }

    pub fn find_app(&self, app_id: Uuid) -> Option<(PathBuf, AppManifest)> {
        self.discover_apps().into_iter().find(|(_, m)| m.id == app_id)
    }

    pub fn apps(&self) -> Vec<AppManifest> {
        self.discover_apps().into_iter().map(|(_, m)| m).collect()
    }

    pub async fn system_status(&self) -> SystemStatus {
        let st = self.inner.lock().await;
        status_of(&st, self.media_bridge.avrcp.is_connected())
    }

    /// Initial burst sent to every freshly connected shell session.
    pub async fn snapshot_events(&self) -> Vec<DaemonEvent> {
        let apps = self.apps();
        let bt = self.media_bridge.avrcp.is_connected();
        let mut st = self.inner.lock().await;
        let mut events = vec![
            DaemonEvent::AppsChanged { apps },
            DaemonEvent::MediaUpdated(st.media.clone()),
            DaemonEvent::SystemStatus(status_of(&st, bt)),
            st.today.weather_event(),
            st.today.agenda_event(),
            DaemonEvent::OnboardingUpdated(self.onboarding.state(st.network).await),
            DaemonEvent::VoiceUpdated(self.voice.state().await),
            self.spotify_event().await,
            DaemonEvent::BluetoothUpdated(self.bt.snapshot().await),
        ];
        let ids: Vec<String> = st.widgets.keys().cloned().collect();
        for id in ids {
            if let Some(snap) = self.render_locked(&mut st, &id) {
                events.push(DaemonEvent::WidgetUpdated(snap));
            }
        }
        events
    }

    /// Renders a widget instance in a fresh 2 MiB QuickJS isolate. Never fails: render errors
    /// produce a native error tree so the shell can show what went wrong.
    fn render_locked(&self, st: &mut DaemonState, instance_id: &str) -> Option<WidgetSnapshot> {
        let stored = st.widgets.get(instance_id)?;
        // First-party widgets (Weather, Calendar) render with live data merged into their state.
        let mut live = stored.clone();
        if let (Some(extra), Some(obj)) = (
            crate::today::widget_live_state(stored.app_id, &st.today),
            live.state.as_object_mut(),
        ) {
            obj.extend(extra);
        }
        let active = &live;
        let tree = match self.render_tree(active) {
            Ok(tree) => tree,
            Err(err) => {
                warn!(%instance_id, err = %format!("{err:#}"), "QuickJS widget render failed");
                error_tree(&active.widget_id, &format!("{err:#}"))
            }
        };
        Some(WidgetSnapshot {
            instance_id: instance_id.to_string(),
            app_id: active.app_id,
            widget_id: active.widget_id.clone(),
            size: active.size,
            tree,
        })
    }

    fn render_tree(&self, active: &ActiveWidget) -> anyhow::Result<WidgetNode> {
        let (dir, manifest) = self
            .find_app(active.app_id)
            .ok_or_else(|| anyhow::anyhow!("app {} is not installed", active.app_id))?;
        let decl = manifest
            .widgets
            .iter()
            .find(|w| w.id == active.widget_id)
            .ok_or_else(|| anyhow::anyhow!("{} has no widget `{}`", manifest.name, active.widget_id))?;
        if !decl.sizes.contains(&active.size) {
            anyhow::bail!("size {:?} not supported by `{}`", active.size, decl.id);
        }
        let rel = safe_relative(&decl.entry)
            .ok_or_else(|| anyhow::anyhow!("unsafe widget entry path `{}`", decl.entry))?;
        let script = fs::read_to_string(dir.join(rel))?;
        let state_json = serde_json::to_string(&active.state)?;
        WidgetSandbox::new()?.render(&script, &state_json, active.size)
    }

    /// Re-renders every live instance of `app_id` (used after a hot install). Returns the count.
    pub async fn refresh_app_widgets(&self, app_id: Uuid) -> usize {
        let mut st = self.inner.lock().await;
        let ids: Vec<String> = st
            .widgets
            .iter()
            .filter(|(_, w)| w.app_id == app_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            if let Some(snap) = self.render_locked(&mut st, id) {
                self.emit(DaemonEvent::WidgetUpdated(snap));
            }
        }
        ids.len()
    }

    pub async fn handle_shell_command(&self, cmd: ShellCommand) {
        debug!(?cmd, "ShellCommand");
        let mut st = self.inner.lock().await;
        let mut status_changed = false;
        match cmd {
            ShellCommand::LaunchApp { app_id } => {
                let entry = self
                    .find_app(app_id)
                    .and_then(|(_, m)| m.app.map(|a| a.entry))
                    .unwrap_or_else(|| "index.html".into());
                let url = format!("{}/apps/{app_id}/{entry}", self.config.app_base_url);
                if let Err(err) = st.lifecycle.launch_or_resume(app_id, &url).await {
                    warn!(%app_id, %err, "launch failed");
                }
                status_changed = true;
            }
            ShellCommand::ReturnHome { freeze_active } => {
                let _ = if freeze_active {
                    st.lifecycle.freeze_active().await
                } else {
                    st.lifecycle.evict_active().await
                };
                status_changed = true;
            }
            ShellCommand::EvictActiveApp => {
                let _ = st.lifecycle.evict_active().await;
                status_changed = true;
            }
            ShellCommand::AddWidget { instance_id, app_id, widget_id, size } => {
                let w = st.widgets.entry(instance_id.clone()).or_insert_with(|| ActiveWidget {
                    app_id,
                    widget_id: widget_id.clone(),
                    size,
                    state: default_widget_state(),
                });
                w.app_id = app_id;
                w.widget_id = widget_id;
                w.size = size;
                if let Some(snap) = self.render_locked(&mut st, &instance_id) {
                    self.emit(DaemonEvent::WidgetUpdated(snap));
                }
            }
            ShellCommand::ResizeWidget { instance_id, size } => {
                if let Some(w) = st.widgets.get_mut(&instance_id) {
                    w.size = size;
                }
                if let Some(snap) = self.render_locked(&mut st, &instance_id) {
                    self.emit(DaemonEvent::WidgetUpdated(snap));
                }
            }
            ShellCommand::RemoveWidget { instance_id } => {
                st.widgets.remove(&instance_id);
            }
            ShellCommand::WidgetAction { instance_id, action } => {
                if let Some(w) = st.widgets.get_mut(&instance_id) {
                    if action.contains("toggle") {
                        let cur = w.state.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
                        w.state["on"] = json!(!cur);
                    }
                }
                if let Some(snap) = self.render_locked(&mut st, &instance_id) {
                    self.emit(DaemonEvent::WidgetUpdated(snap));
                }
            }
            ShellCommand::SetBrightness { pct } => {
                drop(st);
                let applied = self.display.set_brightness(pct).await;
                let status = {
                    let mut st = self.inner.lock().await;
                    st.brightness_pct = applied;
                    status_of(&st, self.media_bridge.avrcp.is_connected())
                };
                self.emit(DaemonEvent::SystemStatus(status));
                return;
            }
            ShellCommand::SetVolume { pct } => {
                let pct = pct.min(100);
                let playing = st.media.is_playing;
                st.media.volume_pct = pct;
                let media_snapshot = st.media.clone();
                drop(st);
                self.media_bridge.dispatch(MediaCommand::SetVolume(pct), playing).await;
                self.emit(DaemonEvent::MediaUpdated(media_snapshot));
                return;
            }
            ShellCommand::MediaTogglePlay => {
                let was_playing = st.media.is_playing;
                st.media.is_playing = !was_playing;
                let media_snapshot = st.media.clone();
                drop(st);
                self.media_bridge.dispatch(MediaCommand::TogglePlay, was_playing).await;
                self.emit(DaemonEvent::MediaUpdated(media_snapshot));
                return;
            }
            ShellCommand::MediaNext => {
                let playing = st.media.is_playing;
                drop(st);
                self.media_bridge.dispatch(MediaCommand::Next, playing).await;
                return;
            }
            ShellCommand::MediaPrev => {
                let playing = st.media.is_playing;
                drop(st);
                self.media_bridge.dispatch(MediaCommand::Previous, playing).await;
                return;
            }
            ShellCommand::SleepDisplay => {
                drop(st);
                self.display.sleep().await;
                let status = {
                    let mut st = self.inner.lock().await;
                    st.brightness_pct = 0;
                    status_of(&st, self.media_bridge.avrcp.is_connected())
                };
                self.emit(DaemonEvent::SystemStatus(status));
                return;
            }
            ShellCommand::ConfirmPairing { accept } => {
                drop(st);
                self.onboarding.answer_pairing(accept).await;
                return;
            }
            ShellCommand::BluetoothSetPower { on } => {
                drop(st);
                self.bt.set_powered(on).await;
                info!(on, "Bluetooth turned {}", if on { "on" } else { "off" });
                if !on {
                    self.emit(DaemonEvent::Toast {
                        message: "Bluetooth off: phone controls and internet disconnected".into(),
                    });
                }
                return;
            }
            ShellCommand::BluetoothScan { on } => {
                drop(st);
                self.bt.request_scan(on).await;
                return;
            }
            ShellCommand::BluetoothConnect { address } => {
                drop(st);
                #[cfg(target_os = "linux")]
                tokio::spawn(crate::hardware::bt_setup::connect_device(self.clone(), address));
                #[cfg(not(target_os = "linux"))]
                info!(%address, "Host dev: Bluetooth connections are only available on the device");
                return;
            }
            ShellCommand::BluetoothForget { address } => {
                drop(st);
                #[cfg(target_os = "linux")]
                tokio::spawn(crate::hardware::bt_setup::forget_device(self.clone(), address));
                #[cfg(not(target_os = "linux"))]
                info!(%address, "Host dev: Bluetooth devices are only managed on the device");
                return;
            }
            ShellCommand::AcceptSetupSuggestion => {
                drop(st);
                self.accept_setup_suggestion().await;
                return;
            }
            ShellCommand::PairPhone { address } => {
                drop(st);
                #[cfg(target_os = "linux")]
                tokio::spawn(crate::hardware::bt_setup::pair_phone(self.clone(), address));
                #[cfg(not(target_os = "linux"))]
                info!(%address, "Host dev: Bluetooth pairing is only available on the device");
                return;
            }
            ShellCommand::VoiceStart => {
                drop(st);
                self.voice.start().await;
                return;
            }
            ShellCommand::VoiceStop => {
                drop(st);
                self.voice.stop().await;
                return;
            }
            ShellCommand::RestartOnboarding => {
                let network = st.network;
                drop(st);
                self.onboarding.restart(network).await;
                return;
            }
            ShellCommand::SkipOnboarding => {
                let network = st.network;
                drop(st);
                self.onboarding.complete(network).await;
                return;
            }
            ShellCommand::UserActivity => {
                drop(st);
                // Resets the idle timer; only report status if the screen actually woke.
                if self.display.wake().await {
                    let pct = self.display.status().await.current_brightness_pct;
                    let status = {
                        let mut st = self.inner.lock().await;
                        st.brightness_pct = pct;
                        status_of(&st, self.media_bridge.avrcp.is_connected())
                    };
                    self.emit(DaemonEvent::SystemStatus(status));
                }
                return;
            }
            ShellCommand::BluetoothDiscoverable { seconds } => {
                drop(st);
                let seconds = seconds.min(300);
                let message = match self
                    .media_bridge
                    .avrcp
                    .set_discoverable(seconds, self.onboarding.device_name())
                    .await
                {
                    Ok(true) => format!("Pair from your phone: pick “{}” in Bluetooth settings", self.onboarding.device_name()),
                    Ok(false) => "Bluetooth isn't available on this machine".to_string(),
                    Err(err) => format!("Couldn't make the device discoverable ({err})"),
                };
                self.emit(DaemonEvent::Toast { message });
                return;
            }
            ShellCommand::SpotifyLinkStart => {
                drop(st);
                let port = self.public_port;
                self.media_bridge
                    .spotify
                    .link_start(|code| crate::onboarding::page_url("spotify", code, port))
                    .await;
                let ev = self.spotify_event().await;
                self.emit(ev);
                return;
            }
            ShellCommand::SpotifyLinkCancel => {
                drop(st);
                self.media_bridge.spotify.link_cancel().await;
                let ev = self.spotify_event().await;
                self.emit(ev);
                return;
            }
            ShellCommand::SpotifyLogout => {
                drop(st);
                let _ = self.media_bridge.spotify.logout().await;
                let ev = self.spotify_event().await;
                self.emit(ev);
                self.emit(DaemonEvent::Toast { message: "Disconnected from Spotify".into() });
                return;
            }
            ShellCommand::SpotifyListDevices => {
                drop(st);
                match self.media_bridge.spotify.list_devices().await {
                    Ok(list) => {
                        let devices = list
                            .into_iter()
                            .filter_map(|d| {
                                Some(superbird_protocol::SpotifyDeviceInfo {
                                    id: d.id?,
                                    name: d.name,
                                    kind: d.device_type,
                                    is_active: d.is_active,
                                })
                            })
                            .collect();
                        self.emit(DaemonEvent::SpotifyDevices { devices });
                    }
                    Err(err) => {
                        warn!(%err, "Listing Spotify devices failed");
                        self.emit(DaemonEvent::SpotifyDevices { devices: vec![] });
                    }
                }
                return;
            }
            ShellCommand::SpotifyTransfer { device_id } => {
                drop(st);
                let message = match self
                    .media_bridge
                    .spotify
                    .send_command(MediaCommand::TransferDevice(device_id), true)
                    .await
                {
                    Ok(()) => "Moving playback…".to_string(),
                    Err(err) => format!("Couldn't switch devices ({err})"),
                };
                self.emit(DaemonEvent::Toast { message });
                return;
            }
            ShellCommand::RefreshToday => {
                drop(st);
                self.today_refresh.notify_one();
                return;
            }
            ShellCommand::WakeDisplay => {
                drop(st);
                self.display.wake().await;
                let pct = self.display.status().await.current_brightness_pct;
                let status = {
                    let mut st = self.inner.lock().await;
                    st.brightness_pct = pct;
                    status_of(&st, self.media_bridge.avrcp.is_connected())
                };
                self.emit(DaemonEvent::SystemStatus(status));
                return;
            }
        }
        if status_changed {
            self.emit(DaemonEvent::SystemStatus(status_of(
                &st,
                self.media_bridge.avrcp.is_connected(),
            )));
        }
    }

    /// Stops the active web app if it is `app_id` so the next launch picks up the new bundle.
    pub async fn evict_if_active(&self, app_id: Uuid) -> bool {
        let mut st = self.inner.lock().await;
        if st.lifecycle.active_app() == Some(app_id) {
            let _ = st.lifecycle.evict_active().await;
            self.emit(DaemonEvent::SystemStatus(status_of(
                &st,
                self.media_bridge.avrcp.is_connected(),
            )));
            return true;
        }
        false
    }
}

fn status_of(st: &DaemonState, bluetooth_connected: bool) -> SystemStatus {
    SystemStatus {
        brightness_pct: st.brightness_pct,
        display_on: !st.display.is_asleep(),
        network: st.network,
        bluetooth_connected,
        ram_used_mb: st.ram_used_mb,
        ram_total_mb: st.ram_total_mb,
        ram_daemon_mb: st.slices.daemon_mb,
        ram_shell_mb: st.slices.shell_mb,
        ram_app_mb: st.slices.app_mb,
        active_slot: "A".into(),
        active_app_id: st.lifecycle.active_app(),
        app_frozen: st.lifecycle.is_frozen(),
        os_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

fn default_widget_state() -> serde_json::Value {
    json!({ "room": "Living Room", "on": true, "brightness": 80 })
}

pub fn error_tree(widget_id: &str, message: &str) -> WidgetNode {
    WidgetNode::Column {
        gap: 4,
        children: vec![
            WidgetNode::Text {
                value: format!("{} · WIDGET ERROR", widget_id.to_uppercase()),
                style: WidgetTextStyle::Caption,
                color: WidgetColor::Muted,
            },
            WidgetNode::Text {
                value: message.chars().take(140).collect(),
                style: WidgetTextStyle::Body,
                color: WidgetColor::Rose,
            },
        ],
    }
}
