use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AppManifest, InputEvent, WidgetNode, WidgetSize};

/// Live playback state bridged from Spotify / phone companion over BT RFCOMM + iAP2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaState {
    pub track_title: String,
    pub artist: String,
    pub album: String,
    pub artwork_path: Option<String>,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemStatus {
    pub brightness_pct: u8,
    pub wifi_connected: bool,
    pub bluetooth_connected: bool,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    pub active_slot: String,
    pub active_app_id: Option<Uuid>,
    pub app_frozen: bool,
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
}
