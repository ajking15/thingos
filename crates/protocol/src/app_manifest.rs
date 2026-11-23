use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::widget_tree::WidgetSize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppRuntimeKind {
    /// On-demand web app executed inside `app-runtime.slice` (WPE WebKit / Chromium)
    Web,
    /// Built-in native view handled directly by `superbird-shell`
    Native,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    #[serde(rename = "net.lan")]
    NetLan,
    #[serde(rename = "net.proxy")]
    NetProxy,
    Kv,
    #[serde(rename = "media.read")]
    MediaRead,
    #[serde(rename = "media.control")]
    MediaControl,
    Notifications,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetDecl {
    pub id: String,
    pub title: String,
    /// Path inside the .ctapp bundle to the QuickJS ESM entrypoint (e.g. `widgets/main.mjs`)
    pub entry: String,
    pub sizes: Vec<WidgetSize>,
    #[serde(default = "default_refresh")]
    pub refresh_seconds: u32,
}

fn default_refresh() -> u32 {
    60
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntrypoint {
    pub entry: String,
    #[serde(default = "default_runtime")]
    pub runtime: AppRuntimeKind,
}

fn default_runtime() -> AppRuntimeKind {
    AppRuntimeKind::Web
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFieldType {
    String,
    Url,
    Secret,
    Boolean,
    Number,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: ConfigFieldType,
    #[serde(default)]
    pub required: bool,
}

/// Canonical `.ctapp` manifest.json schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppManifest {
    pub id: Uuid,
    pub name: String,
    pub version: String,
    pub icon: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub app: Option<AppEntrypoint>,
    #[serde(default)]
    pub widgets: Vec<WidgetDecl>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub config: Vec<ConfigField>,
}
