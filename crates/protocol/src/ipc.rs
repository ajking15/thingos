use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AppManifest, InputEvent, WidgetNode, WidgetSize};

/// Live playback state bridged from Spotify / phone companion over BT RFCOMM + iAP2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaState {
    pub track_title: String,
    pub artist: String,
    pub album: String,
    /// Artwork as reported by the source (for Spotify, an HTTPS image URL). Web apps use this.
    pub artwork_path: Option<String>,
    /// Local cached copy of the artwork, written by `superbirdd`, for the native shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_file: Option<String>,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume_pct: u8,
}

/// How the device currently reaches the network. The Car Thing has no Wi-Fi radio,
/// so the normal path is Bluetooth PAN tethering through the paired phone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkLink {
    /// Bluetooth PAN (`bnep*`) through the paired phone.
    BtPan,
    /// USB gadget networking (CDC-NCM `usb*`) to a computer.
    Usb,
    /// A USB Wi-Fi dongle in USB host mode (`wl*`).
    Wifi,
    /// Any other link that is up (Ethernet adapters, or the host machine in dev).
    Other,
    #[default]
    Offline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemStatus {
    pub brightness_pct: u8,
    /// False while the backlight is off (auto-sleep or Sleep). The shell swallows the
    /// touch that wakes it, like the daemon does for hardware buttons.
    #[serde(default = "default_true")]
    pub display_on: bool,
    #[serde(default)]
    pub network: NetworkLink,
    pub bluetooth_connected: bool,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    /// Per-slice memory (cgroup v2 `memory.current`), 0 when unavailable (host dev).
    #[serde(default)]
    pub ram_daemon_mb: u32,
    #[serde(default)]
    pub ram_shell_mb: u32,
    #[serde(default)]
    pub ram_app_mb: u32,
    pub active_slot: String,
    pub active_app_id: Option<Uuid>,
    pub app_frozen: bool,
}

/// Current conditions for the configured city (Weather app config), from Open-Meteo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherState {
    pub city: String,
    /// Rounded, in `unit`.
    pub temp: i32,
    pub high: i32,
    pub low: i32,
    /// "F" or "C".
    pub unit: String,
    /// Human-readable condition, e.g. "Partly Cloudy".
    pub condition: String,
    /// Bundled icon id for the condition (see the shell's icon set).
    pub icon: String,
}

/// First-boot setup. The Car Thing has no keyboard and no Wi-Fi, so the phone provides both:
/// internet over Bluetooth tethering, and a setup page opened from a QR code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    /// Waiting for a phone to pair over Bluetooth.
    PairPhone,
    /// Phone paired; waiting for its Bluetooth tethering (or any network) to come up.
    ConnectInternet,
    /// Network is up; the user finishes on the phone via the QR code.
    FinishOnPhone,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingState {
    pub step: OnboardingStep,
    /// Bluetooth name the phone should pick, e.g. "ThingOS-4F2A".
    pub device_name: String,
    /// Paired phone's name, once known.
    pub phone_name: Option<String>,
    /// Passkey to compare with the phone while a pairing request waits for confirmation.
    pub passkey: Option<u32>,
    /// Setup page URL encoded in the QR code (includes the one-time code).
    pub setup_url: Option<String>,
    /// One-time code that authorizes the setup page; shown so it can be typed if needed.
    pub setup_code: String,
}

/// Push-to-talk voice assistant: the device mic is passed to the phone's assistant
/// (Siri / Google Assistant) over Bluetooth Hands-Free voice recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoicePhase {
    Idle,
    /// Connecting hands-free to the phone and asking it to start its assistant.
    Connecting,
    /// The phone's assistant is listening to the device mic.
    Listening,
    /// The last attempt failed; `message` says why.
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceState {
    pub phase: VoicePhase,
    /// Mic level 0.0..=1.0 while listening (for the on-screen meter).
    #[serde(default)]
    pub level: f32,
    #[serde(default)]
    pub message: Option<String>,
}

/// One entry of the Calendar app's agenda for today.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgendaItem {
    /// As entered, e.g. "2:00 PM".
    pub time: String,
    pub title: String,
    #[serde(default)]
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetSnapshot {
    pub instance_id: String,
    pub app_id: Uuid,
    pub widget_id: String,
    pub size: WidgetSize,
    pub tree: WidgetNode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastMediaKind {
    Youtube,
    DirectVideo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CastItem {
    pub id: String,
    pub url: String,
    pub video_id: Option<String>,
    pub kind: CastMediaKind,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub muted: bool,
    pub start_sec: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CastState {
    pub active: Option<CastItem>,
    pub queue: Vec<CastItem>,
    pub is_playing: bool,
    pub muted: bool,
    pub position_sec: u32,
}

/// Messages streamed from `superbirdd` -> `superbird-shell` over Unix socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    Input(InputEvent),
    MediaUpdated(MediaState),
    CastUpdated(CastState),
    CastCommand { action: String, value: Option<f64> },
    SystemStatus(SystemStatus),
    /// Weather for the home screen. `weather` is `None` when no city is configured or the
    /// last fetch failed; `note` then says why ("Set a city in the Weather app").
    WeatherUpdated {
        weather: Option<WeatherState>,
        #[serde(default)]
        note: Option<String>,
    },
    /// Next agenda item today from the Calendar app (`None` when nothing is left today).
    AgendaUpdated { next: Option<AgendaItem> },
    /// First-boot setup progress; `step == Done` once complete.
    OnboardingUpdated(OnboardingState),
    /// Voice assistant session progress and mic level (~10 Hz while listening).
    VoiceUpdated(VoiceState),
    /// An app (the Settings app) asked to run phone setup again. The shell must get a
    /// physical confirmation on the device before sending `RestartOnboarding`.
    SetupRestartRequested,
    WidgetUpdated(WidgetSnapshot),
    AppsChanged { apps: Vec<AppManifest> },
    /// A `.ctapp` bundle was (re)installed via `POST /api/apps/install`.
    /// Web apps listening on their app WebSocket use this as a hot-reload hint.
    AppInstalled { app: AppManifest, sha256: String },
    AppUninstalled { app_id: Uuid },
    Toast { message: String },
}

/// Commands sent from `superbird-shell` -> `superbirdd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ShellCommand {
    LaunchApp { app_id: Uuid },
    ReturnHome { freeze_active: bool },
    EvictActiveApp,
    WidgetAction { instance_id: String, action: String },
    /// Registers (or re-registers after reconnect) a homescreen widget instance so the
    /// daemon renders it in the QuickJS sandbox and streams back `WidgetUpdated`.
    /// Idempotent: re-sending an existing `instance_id` simply re-renders it.
    AddWidget {
        instance_id: String,
        app_id: Uuid,
        widget_id: String,
        size: WidgetSize,
    },
    ResizeWidget { instance_id: String, size: WidgetSize },
    RemoveWidget { instance_id: String },
    SetBrightness { pct: u8 },
    SetVolume { pct: u8 },
    MediaTogglePlay,
    MediaNext,
    MediaPrev,
    SleepDisplay,
    WakeDisplay,
    /// The user touched the screen (or used a mouse/keyboard in host dev). Resets the
    /// display idle timer and wakes a dimmed or sleeping screen. Throttled by the shell.
    UserActivity,
    /// Answer to an on-screen Bluetooth pairing confirmation (passkey match).
    ConfirmPairing { accept: bool },
    /// Skip first-boot setup (it can be re-run later).
    SkipOnboarding,
    /// Run phone setup again, after the user confirmed on the device.
    RestartOnboarding,
    /// Push-to-talk: start / stop passing the device mic to the phone's voice assistant.
    VoiceStart,
    VoiceStop,
}

fn default_true() -> bool {
    true
}
