//! axum HTTP + WebSocket app server for `superbirdd`.
//!
//! | Route                          | Purpose                                                    |
//! |--------------------------------|------------------------------------------------------------|
//! | `GET  /api/health`             | Liveness + version                                         |
//! | `GET  /api/apps`               | Installed (and dev) app manifests                          |
//! | `POST /api/apps/install`       | Hot-install a raw `.ctapp` body (optional SHA-256 header)  |
//! | `DELETE /api/apps/{id}`        | Uninstall an app                                           |
//! | `GET  /api/shell/ws`           | Shell IPC: `DaemonEvent` out / `ShellCommand` in (JSON)    |
//! | `POST /api/dev/input`         | Dev/test: inject an `InputEvent` (needs SUPERBIRD_DEV_INPUT=1) |
//! | `GET  /api/apps/{id}/ws`       | Per-app event stream filtered by manifest permissions      |
//! | `GET  /apps/{id}/{*path}`      | Static files of installed web apps                         |

use std::path::PathBuf;

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use superbird_protocol::{DaemonEvent, Permission, ShellCommand};
use tokio::sync::broadcast::error::RecvError;
use tracing::{info, warn};
use uuid::Uuid;

use crate::installer::safe_relative;
use crate::media::cast::{CAST_REMOTE_HTML, MAX_CAST_UPLOAD_BYTES, YOUTUBE_CAST_APP_ID};
use crate::media::MediaCommand;
use crate::state::AppState;

pub const SHA256_HEADER: &str = "x-ctapp-sha256";
pub const SWU_SHA256_HEADER: &str = "x-swu-sha256";
/// Max `.swu` OTA image size accepted in-band (256 MB).
const MAX_SWU_BYTES: usize = 256 * 1024 * 1024;

/// Loopback-only router for the WebView app runtime (`127.0.0.1:8892`), exposing only static
/// app assets and the permission-filtered per-app WebSocket (no install/admin endpoints).
pub fn app_runtime_router(state: AppState) -> Router {
    Router::new()
        // Apps can only *ask*; the shell gets a physical confirmation on the device.
        .route("/api/system/setup/request", post(setup_restart_request))
        .route("/api/apps/{id}/ws", get(app_ws))
        .route("/api/apps/{id}/kv", get(app_kv_get).put(app_kv_set).delete(app_kv_delete))
        .route("/api/apps/{id}/config", get(app_config_get).put(app_config_set))
        .route("/api/media/status", get(media_status))
        .route("/api/bluetooth/discoverable", post(bluetooth_discoverable))
        .route("/api/cast/status", get(cast_status))
        .route("/api/cast/play", post(cast_play))
        .route("/api/cast/control", post(cast_control))
        .route("/api/cast/media/{file}", get(cast_media_file))
        .route("/api/ota/status", get(ota_status))
        .route("/api/spotify/devices", get(spotify_devices))
        .route("/api/spotify/transfer", post(spotify_transfer))
        .route("/apps/{id}", get(app_root_redirect))
        .route("/apps/{id}/", get(app_index))
        .route("/apps/{id}/{*path}", get(app_file))
        .with_state(state)
}

pub fn router(state: AppState) -> Router {
    let body_limit = state.config.max_bundle_bytes;

    // Reachable without the admin token. On the device this port is open to every attached
    // network, so keep this list to read-only info, the setup page (own one-time code),
    // the Spotify OAuth browser flow, app assets, and LAN casting (the point of ThingCast).
    let public = Router::new()
        .route("/api/health", get(health))
        .route("/api/apps", get(list_apps))
        .route("/setup", get(setup_page))
        .route("/api/setup", post(setup_submit))
        .route("/cast", get(cast_remote_page))
        .route(
            "/api/cast/upload",
            post(cast_upload).layer(DefaultBodyLimit::max(MAX_CAST_UPLOAD_BYTES)),
        )
        .route("/api/cast/status", get(cast_status))
        .route("/api/cast/play", post(cast_play))
        .route("/api/cast/control", post(cast_control))
        .route("/api/cast/media/{file}", get(cast_media_file))
        .route("/api/ota/status", get(ota_status))
        .route("/spotify", get(spotify_page))
        .route("/api/spotify/link", get(spotify_link_info).post(spotify_link_save))
        .route("/api/spotify/login", get(spotify_login))
        .route("/api/spotify/callback", get(spotify_callback))
        .route("/apps/{id}", get(app_root_redirect))
        .route("/apps/{id}/", get(app_index))
        .route("/apps/{id}/{*path}", get(app_file));

    // Everything that changes the system, drives the UI, or reads app data/secrets.
    let admin = Router::new()
        .route(
            "/api/apps/install",
            post(install_app).layer(DefaultBodyLimit::max(body_limit)),
        )
        .route("/api/apps/{id}", delete(uninstall_app))
        .route("/api/apps/{id}/ws", get(app_ws))
        .route("/api/apps/{id}/kv", get(app_kv_get).put(app_kv_set).delete(app_kv_delete))
        .route("/api/apps/{id}/config", get(app_config_get).put(app_config_set))
        .route("/api/shell/ws", get(shell_ws))
        .route("/api/dev/input", post(dev_input))
        .route("/api/media/status", get(media_status))
        .route("/api/bluetooth/discoverable", post(bluetooth_discoverable))
        .route(
            "/api/ota/install",
            post(ota_install).layer(DefaultBodyLimit::max(MAX_SWU_BYTES)),
        )
        .route("/api/ota/confirm", post(ota_confirm))
        .route("/api/ota/reboot", post(ota_reboot))
        .route("/api/spotify/logout", post(spotify_logout))
        .route("/api/spotify/devices", get(spotify_devices))
        .route("/api/spotify/transfer", post(spotify_transfer))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), admin_auth));

    public.merge(admin).with_state(state)
}

// ---------------------------------------------------------------------------------------------
// Errors

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

/// Bearer-token check for privileged endpoints (see `auth.rs`). Also applied to every route
/// in the admin router by `admin_auth`; handlers that change the system call it too.
fn check_token(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(expected) = &state.config.admin_token else {
        return Ok(());
    };
    let header = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    if crate::auth::bearer_matches(expected, header) {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::UNAUTHORIZED, "missing or invalid admin token"))
    }
}

/// Middleware for the admin router.
async fn admin_auth(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    match check_token(&state, req.headers()) {
        Ok(()) => next.run(req).await,
        Err(err) => err.into_response(),
    }
}

fn parse_app_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid app id"))
}

// ---------------------------------------------------------------------------------------------
// REST

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    let status = state.system_status().await;
    let display = state.display.status().await;
    let psi = state.inner.lock().await.last_psi;
    Json(json!({
        "ok": true,
        "service": "superbirdd",
        "version": env!("CARGO_PKG_VERSION"),
        "active_app_id": status.active_app_id,
        "admin_auth": state.config.admin_token.is_some(),
        "display": display,
        "memory": {
            "used_mb": status.ram_used_mb,
            "total_mb": status.ram_total_mb,
            "psi": psi,
        },
    }))
}

async fn list_apps(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let st = state.clone();
    let apps = tokio::task::spawn_blocking(move || st.apps()).await.map_err(internal)?;
    Ok(Json(json!({ "apps": apps })))
}

async fn install_app(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    check_token(&state, &headers)?;
    if body.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "empty request body; POST the raw .ctapp bytes"));
    }
    let expected_sha = headers
        .get(SHA256_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let outcome = {
        let _guard = state.install_lock.lock().await;
        let installer = state.installer.clone();
        tokio::task::spawn_blocking(move || installer.install_bytes(&body, expected_sha.as_deref()))
            .await
            .map_err(internal)?
            .map_err(|err| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{err:#}")))?
    };

    let app_id = outcome.manifest.id;
    let evicted = state.evict_if_active(app_id).await;
    state.emit(DaemonEvent::AppInstalled {
        app: outcome.manifest.clone(),
        sha256: outcome.sha256.clone(),
    });
    state.emit(DaemonEvent::AppsChanged { apps: state.apps() });
    let refreshed = state.refresh_app_widgets(app_id).await;
    state.emit(DaemonEvent::Toast {
        message: format!(
            "{} {} v{}",
            if outcome.replaced { "Updated" } else { "Installed" },
            outcome.manifest.name,
            outcome.manifest.version
        ),
    });
    info!(%app_id, refreshed, evicted, "Hot-installed app");

    let status = if outcome.replaced { StatusCode::OK } else { StatusCode::CREATED };
    Ok((
        status,
        Json(json!({
            "app": outcome.manifest,
            "sha256": outcome.sha256,
            "files": outcome.files,
            "unpacked_bytes": outcome.unpacked_bytes,
            "replaced": outcome.replaced,
            "widgets_refreshed": refreshed,
            "app_restarted": evicted,
        })),
    ))
}

async fn uninstall_app(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    check_token(&state, &headers)?;
    let app_id = parse_app_id(&id)?;
    let removed = {
        let _guard = state.install_lock.lock().await;
        let installer = state.installer.clone();
        tokio::task::spawn_blocking(move || installer.uninstall(app_id))
            .await
            .map_err(internal)?
            .map_err(internal)?
    };
    if !removed {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "app not installed"));
    }
    state.evict_if_active(app_id).await;
    state.emit(DaemonEvent::AppUninstalled { app_id });
    state.emit(DaemonEvent::AppsChanged { apps: state.apps() });
    state.refresh_app_widgets(app_id).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------------------------
// Per-app KV store & settings config (used by @superbird/sdk)

fn app_store_path(state: &AppState, app_id: Uuid, filename: &str) -> Result<PathBuf, ApiError> {
    let dir = state.installer.app_dir(app_id);
    if !dir.exists() && state.find_app(app_id).is_none() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "app not installed"));
    }
    let store_dir = state.config.apps_dir.join(".store").join(app_id.to_string());
    std::fs::create_dir_all(&store_dir).map_err(internal)?;
    Ok(store_dir.join(filename))
}

fn read_json_map(path: &std::path::Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
struct KvKeyQuery {
    key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct KvSetBody {
    key: String,
    value: serde_json::Value,
}

async fn app_kv_get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<KvKeyQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_id = parse_app_id(&id)?;
    let (_, manifest) = state
        .find_app(app_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "app not installed"))?;
    if !manifest.permissions.contains(&Permission::Kv) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "app lacks `kv` permission"));
    }
    let path = app_store_path(&state, app_id, "kv.json")?;
    let map = read_json_map(&path);
    if let Some(key) = q.key {
        Ok(Json(json!({ "key": key, "value": map.get(&key).cloned() })))
    } else {
        Ok(Json(json!({ "entries": map })))
    }
}

async fn app_kv_set(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<KvSetBody>,
) -> Result<StatusCode, ApiError> {
    let app_id = parse_app_id(&id)?;
    let (_, manifest) = state
        .find_app(app_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "app not installed"))?;
    if !manifest.permissions.contains(&Permission::Kv) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "app lacks `kv` permission"));
    }
    let path = app_store_path(&state, app_id, "kv.json")?;
    let mut map = read_json_map(&path);
    map.insert(body.key, body.value);
    std::fs::write(&path, serde_json::to_string_pretty(&map).map_err(internal)?).map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn app_kv_delete(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<KvKeyQuery>,
) -> Result<StatusCode, ApiError> {
    let app_id = parse_app_id(&id)?;
    let (_, manifest) = state
        .find_app(app_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "app not installed"))?;
    if !manifest.permissions.contains(&Permission::Kv) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "app lacks `kv` permission"));
    }
    let key = q
        .key
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing `key` query param"))?;
    let path = app_store_path(&state, app_id, "kv.json")?;
    let mut map = read_json_map(&path);
    map.remove(&key);
    std::fs::write(&path, serde_json::to_string_pretty(&map).map_err(internal)?).map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn app_config_get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_id = parse_app_id(&id)?;
    let path = app_store_path(&state, app_id, "config.json")?;
    let map = read_json_map(&path);
    Ok(Json(json!({ "config": map })))
}

async fn app_config_set(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<serde_json::Map<String, serde_json::Value>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let app_id = parse_app_id(&id)?;
    let path = app_store_path(&state, app_id, "config.json")?;
    std::fs::write(&path, serde_json::to_string_pretty(&body).map_err(internal)?).map_err(internal)?;
    Ok(Json(json!({ "config": body })))
}

// ---------------------------------------------------------------------------------------------
// Media & Spotify Web API (OAuth 2.0 PKCE)

async fn media_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let media = state.inner.lock().await.media.clone();
    let bridge = state.media_bridge.status().await;
    Json(json!({
        "media": media,
        "bridge": bridge,
    }))
}

#[derive(Debug, Deserialize)]
struct DiscoverableBody {
    #[serde(default = "default_discoverable_secs")]
    timeout_secs: u32,
}

fn default_discoverable_secs() -> u32 {
    120
}

// ---------------------------------------------------------------------------------------------
// First-boot phone setup (opened from the QR code on the device)

const SETUP_PAGE: &str = include_str!("setup_page.html");

async fn setup_page() -> Html<&'static str> {
    Html(SETUP_PAGE)
}

#[derive(Debug, Deserialize)]
struct SetupBody {
    code: String,
    #[serde(default)]
    timezone: String,
    #[serde(default)]
    city: String,
    #[serde(default)]
    units: String,
    #[serde(default)]
    calendar_url: String,
}

/// Applies the setup page's choices, authorized by the one-time code on the device screen.
async fn setup_submit(
    State(state): State<AppState>,
    Json(body): Json<SetupBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::onboarding::CodeError;
    match state.onboarding.check_code(&body.code).await {
        Ok(()) => {}
        Err(CodeError::Wrong) => {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "That code doesn't match the one on the device screen."))
        }
        Err(CodeError::LockedOut) => {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many wrong codes. Restart the device to get a new one.",
            ))
        }
        Err(CodeError::AlreadyDone) => {
            return Err(ApiError::new(StatusCode::CONFLICT, "This device is already set up."))
        }
    }

    let mut notes: Vec<String> = Vec::new();
    let tz = body.timezone.trim();
    if !tz.is_empty() {
        match crate::onboarding::apply_timezone(tz).await {
            Ok(_) => {}
            Err(err) => notes.push(format!("The time zone couldn't be set ({err}).")),
        }
    }
    let city = body.city.trim();
    if !city.is_empty() {
        if let Err(err) = crate::today::write_weather_config(&state.config.apps_dir, city, &body.units) {
            notes.push(format!("The weather city couldn't be saved ({err})."));
        }
    }
    let cal = body.calendar_url.trim();
    if !cal.is_empty() {
        match crate::calendar::normalize_url(cal) {
            Some(url) => {
                if let Err(err) = crate::today::write_calendar_url(&state.config.apps_dir, &url) {
                    notes.push(format!("The calendar link couldn't be saved ({err})."));
                }
            }
            None => notes.push("The calendar link should start with https:// or webcal://.".into()),
        }
    }
    state.today_refresh.notify_one();
    let network = state.inner.lock().await.network;
    state.onboarding.complete(network).await;
    // The person holding the one-time code from the screen is the owner: hand them the admin
    // token once, for the developer CLI and OTA (`auth.rs`).
    Ok(Json(json!({ "ok": true, "notes": notes, "admin_token": state.config.admin_token })))
}

/// The Settings app's "Set up phone again". All web apps share one origin, so this can't be
/// restricted to Settings; instead it only triggers an on-device confirmation (rate-limited).
async fn setup_restart_request(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    if state.request_setup_restart().await {
        Ok(Json(json!({ "pending_confirmation": true })))
    } else {
        Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "Setup is already running, or was just requested. Check the Car Thing screen.",
        ))
    }
}

/// Dev/test only: injects a hardware `InputEvent` (button press or dial tick) exactly as
/// if it came from evdev, so UI flows can be scripted without a device. Disabled unless
/// `SUPERBIRD_DEV_INPUT=1`; device units never set it.
async fn dev_input(
    State(state): State<AppState>,
    Json(event): Json<superbird_protocol::InputEvent>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !dev_input_enabled(std::env::var("SUPERBIRD_DEV_INPUT").ok().as_deref()) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "dev input injection is disabled (set SUPERBIRD_DEV_INPUT=1)",
        ));
    }
    // Like real hardware input: wake the display (and reset its idle timer) first.
    if state.display.wake().await {
        let pct = state.display.status().await.current_brightness_pct;
        state.inner.lock().await.brightness_pct = pct;
        state.emit(DaemonEvent::SystemStatus(state.system_status().await));
    }
    state.emit(DaemonEvent::Input(event));
    Ok(Json(json!({ "ok": true })))
}

fn dev_input_enabled(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true"))
}

async fn bluetooth_discoverable(
    State(state): State<AppState>,
    Json(body): Json<DiscoverableBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let hardware_applied = state
        .media_bridge
        .avrcp
        .set_discoverable(body.timeout_secs, state.onboarding.device_name())
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_GATEWAY, format!("{err:#}")))?;
    Ok(Json(json!({
        "discoverable": body.timeout_secs > 0,
        "timeout_secs": body.timeout_secs,
        "hardware_applied": hardware_applied,
        "alias": state.onboarding.device_name(),
    })))
}

const SPOTIFY_PAGE: &str = include_str!("spotify_page.html");

/// Phone page for linking Spotify, opened from the QR code in Settings → Spotify.
async fn spotify_page() -> Html<&'static str> {
    Html(SPOTIFY_PAGE)
}

#[derive(Debug, Deserialize)]
struct LinkCodeQuery {
    #[serde(default)]
    code: String,
}

async fn require_link_code(state: &AppState, code: &str) -> Result<(), ApiError> {
    if state.media_bridge.spotify.link_code_ok(code).await {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "This link has expired. Scan the new code in Settings → Spotify on the Car Thing.",
        ))
    }
}

async fn spotify_link_info(
    State(state): State<AppState>,
    Query(q): Query<LinkCodeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_link_code(&state, &q.code).await?;
    let st = state.media_bridge.spotify.status().await;
    Ok(Json(json!({
        "configured": st.configured,
        "authenticated": st.authenticated,
        "redirect_uri": st.redirect_uri,
    })))
}

#[derive(Debug, Deserialize)]
struct SpotifyLinkBody {
    code: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
}

async fn spotify_link_save(
    State(state): State<AppState>,
    Json(body): Json<SpotifyLinkBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_link_code(&state, &body.code).await?;
    state
        .media_bridge
        .spotify
        .configure(Some(&body.client_id), Some(&body.redirect_uri))
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_REQUEST, err.to_string()))?;
    if state.media_bridge.spotify.client_id().await.is_none() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "Enter your Spotify client ID."));
    }
    let ev = state.spotify_event().await;
    state.emit(ev);
    Ok(Json(json!({ "login_url": format!("/api/spotify/login?code={}", body.code.trim()) })))
}

/// Starts the Spotify login. Needs the current link code (from the device's QR code) so
/// only the person holding the device can link an account.
async fn spotify_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LinkCodeQuery>,
) -> Result<Redirect, ApiError> {
    require_link_code(&state, &q.code).await?;
    let redirect = state.media_bridge.spotify.redirect_uri().await;
    let direct = redirect.starts_with("http://127.0.0.1") || redirect.starts_with("http://[::1]");
    // Where the HTTPS relay sends the browser back: the address this phone used to reach us.
    let origin = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| h.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b)))
        .map(|h| format!("http://{h}"));
    let url = state
        .media_bridge
        .spotify
        .start_auth(if direct { None } else { origin.as_deref() })
        .await
        .map_err(|err| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, err.to_string()))?;
    Ok(Redirect::temporary(&url))
}

#[derive(Debug, Deserialize)]
struct SpotifyCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn spotify_callback(
    State(state): State<AppState>,
    Query(q): Query<SpotifyCallbackQuery>,
) -> Result<Html<String>, ApiError> {
    if let Some(err) = q.error {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("Spotify denied access: {err}")));
    }
    let code = q
        .code
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing OAuth code"))?;
    let st = q
        .state
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing OAuth state"))?;

    state
        .media_bridge
        .spotify
        .finish_auth(&code, &st)
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_GATEWAY, format!("{err:#}")))?;

    // Kick off an immediate playback fetch so the shell updates right away.
    if let Ok(Some((media, _))) = state.media_bridge.spotify.fetch_playback().await {
        state.inner.lock().await.media = media.clone();
        state.emit(DaemonEvent::MediaUpdated(media));
    }
    state.emit(DaemonEvent::Toast {
        message: "Connected to Spotify".into(),
    });
    let ev = state.spotify_event().await;
    state.emit(ev);

    Ok(Html(
        "<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'></head>\
         <body style='background:#0a101d;color:#f8fafc;font-family:system-ui;padding:48px 24px;text-align:center'>\
         <h2>Spotify is connected</h2>\
         <p style='color:#94a3b8'>You can close this page. Your Car Thing now shows album art and your Spotify devices.</p>\
         </body></html>"
            .into(),
    ))
}

async fn spotify_logout(State(state): State<AppState>) -> Result<StatusCode, ApiError> {
    state.media_bridge.spotify.logout().await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn spotify_devices(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let devices = state
        .media_bridge
        .spotify
        .list_devices()
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_GATEWAY, format!("{err:#}")))?;
    Ok(Json(json!({ "devices": devices })))
}

#[derive(Debug, Deserialize)]
struct TransferBody {
    device_id: String,
}

async fn spotify_transfer(
    State(state): State<AppState>,
    Json(body): Json<TransferBody>,
) -> Result<StatusCode, ApiError> {
    state
        .media_bridge
        .spotify
        .send_command(MediaCommand::TransferDevice(body.device_id), true)
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_GATEWAY, format!("{err:#}")))?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------------------------
// ThingCast Receiver & Companion Web Remote

async fn cast_remote_page() -> Html<&'static str> {
    Html(CAST_REMOTE_HTML)
}

async fn cast_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!(state.cast.status().await))
}

#[derive(Debug, Deserialize)]
struct CastPlayBody {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    muted: Option<bool>,
    #[serde(default)]
    start_sec: Option<u32>,
    #[serde(default)]
    enqueue: bool,
}

async fn cast_play(
    State(state): State<AppState>,
    Json(body): Json<CastPlayBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cast_state = state
        .cast
        .play_or_enqueue(&body.url, body.title, body.muted, body.start_sec, body.enqueue)
        .await
        .map_err(|err| ApiError::new(StatusCode::BAD_REQUEST, format!("{err:#}")))?;

    // Wake the display and launch/resume the youtube-cast WebView app automatically.
    state.display.wake().await;
    if let Ok(app_id) = Uuid::parse_str(YOUTUBE_CAST_APP_ID) {
        state
            .handle_shell_command(ShellCommand::LaunchApp { app_id })
            .await;
    }
    if let Some(active) = &cast_state.active {
        state.emit(DaemonEvent::Toast {
            message: format!("Casting: {}", active.title),
        });
    }
    state.emit(DaemonEvent::CastUpdated(cast_state.clone()));
    Ok(Json(json!(cast_state)))
}

#[derive(Debug, Deserialize)]
struct CastUploadQuery {
    #[serde(default)]
    name: Option<String>,
}

async fn cast_upload(
    State(state): State<AppState>,
    Query(q): Query<CastUploadQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ext = q
        .name
        .as_deref()
        .and_then(|n| n.rsplit('.').next())
        .unwrap_or("mp4");
    let filename = state
        .cast
        .store_upload(&body, ext)
        .map_err(|err| ApiError::new(StatusCode::BAD_REQUEST, format!("{err:#}")))?;
    let url = format!("/api/cast/media/{filename}");
    let title = q.name.unwrap_or_else(|| "Local Video".into());
    let cast_state = state
        .cast
        .play_or_enqueue(&url, Some(title), None, Some(0), false)
        .await
        .map_err(internal)?;

    state.display.wake().await;
    if let Ok(app_id) = Uuid::parse_str(YOUTUBE_CAST_APP_ID) {
        state
            .handle_shell_command(ShellCommand::LaunchApp { app_id })
            .await;
    }
    state.emit(DaemonEvent::CastUpdated(cast_state.clone()));
    Ok(Json(json!(cast_state)))
}

async fn cast_media_file(
    State(state): State<AppState>,
    AxumPath(file): AxumPath<String>,
) -> Result<Response, ApiError> {
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "cast media not found");
    let path = state.cast.upload_path(&file).ok_or_else(not_found)?;
    let bytes = tokio::fs::read(&path).await.map_err(|_| not_found())?;
    let ct = match path.extension().and_then(|e| e.to_str()) {
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        _ => "video/mp4",
    };
    let mut resp = Response::new(Body::from(bytes));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[derive(Debug, Deserialize)]
struct CastControlBody {
    action: String,
    #[serde(default)]
    value: Option<f64>,
}

async fn cast_control(
    State(state): State<AppState>,
    Json(body): Json<CastControlBody>,
) -> Json<serde_json::Value> {
    let (cast_state, stopped) = state.cast.apply_control(&body.action, body.value).await;
    state.emit(DaemonEvent::CastCommand {
        action: body.action,
        value: body.value,
    });
    state.emit(DaemonEvent::CastUpdated(cast_state.clone()));
    if stopped {
        state
            .handle_shell_command(ShellCommand::ReturnHome { freeze_active: true })
            .await;
    }
    Json(json!(cast_state))
}

// ---------------------------------------------------------------------------------------------
// In-Band A/B OTA (SWUpdate + U-Boot 3-strike rollback)

async fn ota_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let status = state.ota.status().await;
    Json(json!(status))
}

async fn ota_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_token(&state, &headers)?;
    if body.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "empty body; POST the raw .swu archive",
        ));
    }
    let expected_sha = headers
        .get(SWU_SHA256_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let outcome = state
        .ota
        .install_swu(&body, expected_sha.as_deref())
        .await
        .map_err(|err| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{err:#}")))?;

    state.emit(DaemonEvent::Toast {
        message: format!(
            "OTA staged to Slot {} — reboot to apply",
            outcome.target_slot.label()
        ),
    });
    Ok(Json(json!(outcome)))
}

async fn ota_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_token(&state, &headers)?;
    let confirmed = state.ota.confirm_boot_healthy().map_err(internal)?;
    Ok(Json(json!({ "confirmed": confirmed, "status": state.ota.status().await })))
}

async fn ota_reboot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    check_token(&state, &headers)?;
    state.ota.reboot().await.map_err(internal)?;
    Ok(StatusCode::ACCEPTED)
}

// ---------------------------------------------------------------------------------------------
// Static web-app hosting

async fn app_root_redirect(AxumPath(id): AxumPath<String>) -> Redirect {
    Redirect::permanent(&format!("/apps/{id}/"))
}

async fn app_index(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let app_id = parse_app_id(&id)?;
    let entry = state
        .find_app(app_id)
        .and_then(|(_, m)| m.app.map(|a| a.entry))
        .unwrap_or_else(|| "index.html".into());
    serve_app_file(&state, app_id, &entry).await
}

async fn app_file(
    State(state): State<AppState>,
    AxumPath((id, path)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    let app_id = parse_app_id(&id)?;
    serve_app_file(&state, app_id, &path).await
}

async fn serve_app_file(state: &AppState, app_id: Uuid, rel: &str) -> Result<Response, ApiError> {
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "not found");
    let rel = safe_relative(rel).ok_or_else(not_found)?;
    let (dir, _) = state.find_app(app_id).ok_or_else(not_found)?;
    let mut path: PathBuf = dir.join(&rel);
    if path.is_dir() {
        path.push("index.html");
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| not_found())?;
    let mut resp = Response::new(Body::from(bytes));
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(&path)));
    // Hot installs must be visible immediately.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    Ok(resp)
}

fn content_type(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------------------------
// WebSockets

async fn shell_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| shell_session(socket, state))
}

async fn send_event(sink: &mut futures_util::stream::SplitSink<WebSocket, Message>, ev: &DaemonEvent) -> bool {
    match serde_json::to_string(ev) {
        Ok(text) => sink.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

/// Full-duplex shell IPC session (replaces the old newline-delimited TCP protocol).
async fn shell_session(socket: WebSocket, state: AppState) {
    info!("Shell connected over WebSocket");
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.events.subscribe();

    for ev in state.snapshot_events().await {
        if !send_event(&mut sink, &ev).await {
            return;
        }
    }

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => if !send_event(&mut sink, &ev).await { break },
                Err(RecvError::Lagged(n)) => warn!(skipped = n, "Shell session lagging; dropped events"),
                Err(RecvError::Closed) => break,
            },
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ShellCommand>(&text) {
                    Ok(cmd) => state.handle_shell_command(cmd).await,
                    Err(err) => warn!(%err, "Invalid ShellCommand JSON"),
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    info!("Shell WebSocket closed");
}

async fn app_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let app_id = parse_app_id(&id)?;
    let (_, manifest) = state
        .find_app(app_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "app not installed"))?;
    let perms = manifest.permissions;
    Ok(ws.on_upgrade(move |socket| app_session(socket, state, app_id, perms)))
}

/// Event stream for a running web app. Media events require `media.read`; media commands
/// require `media.control`. `app_installed` for this app id doubles as a hot-reload hint.
async fn app_session(socket: WebSocket, state: AppState, app_id: Uuid, perms: Vec<Permission>) {
    let can_read_media = perms.contains(&Permission::MediaRead);
    let can_control_media = perms.contains(&Permission::MediaControl);
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.events.subscribe();

    let is_cast_app = Uuid::parse_str(YOUTUBE_CAST_APP_ID).ok() == Some(app_id);
    let allowed = |ev: &DaemonEvent| match ev {
        DaemonEvent::Input(_) | DaemonEvent::SystemStatus(_) => true,
        DaemonEvent::MediaUpdated(_) => can_read_media,
        DaemonEvent::CastUpdated(_) | DaemonEvent::CastCommand { .. } => is_cast_app,
        DaemonEvent::AppInstalled { app, .. } => app.id == app_id,
        DaemonEvent::AppUninstalled { app_id: id } => *id == app_id,
        _ => false,
    };

    let mut initial = vec![DaemonEvent::SystemStatus(state.system_status().await)];
    if can_read_media {
        initial.push(DaemonEvent::MediaUpdated(state.inner.lock().await.media.clone()));
    }
    if is_cast_app {
        initial.push(DaemonEvent::CastUpdated(state.cast.status().await));
    }
    for ev in &initial {
        if !send_event(&mut sink, ev).await {
            return;
        }
    }

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) if allowed(&ev) => if !send_event(&mut sink, &ev).await { break },
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    let cmd = match serde_json::from_str::<ShellCommand>(&text) {
                        Ok(cmd) => cmd,
                        Err(err) => { warn!(%app_id, %err, "Invalid app command"); continue; }
                    };
                    let permitted = match &cmd {
                        ShellCommand::ReturnHome { .. } => true,
                        ShellCommand::MediaTogglePlay
                        | ShellCommand::MediaNext
                        | ShellCommand::MediaPrev
                        | ShellCommand::SetVolume { .. } => can_control_media,
                        _ => false,
                    };
                    if permitted {
                        state.handle_shell_command(cmd).await;
                    } else {
                        let err = json!({ "event": "error", "message": "command not permitted for this app" });
                        if sink.send(Message::Text(err.to_string().into())).await.is_err() { break }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::tests::{build_zip, manifest_json, temp_apps_dir, valid_bundle, TEST_APP_ID};
    use crate::state::Config;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sha2::{Digest, Sha256};
    use superbird_protocol::WidgetSize;
    use tower::ServiceExt;

    fn test_state(token: Option<&str>) -> (AppState, PathBuf) {
        let dir = temp_apps_dir();
        let state = AppState::new(Config {
            bind_addr: "127.0.0.1:0".into(),
            app_bind_addr: None,
            apps_dir: dir.clone(),
            dev_apps_dir: None,
            admin_token: token.map(str::to_owned),
            max_bundle_bytes: 1024 * 1024,
            app_base_url: "http://localhost:8891".into(),
        });
        (state, dir)
    }

    async fn body_json(resp: Response) -> serde_json::Value {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn install_req() -> axum::http::request::Builder {
        Request::post("/api/apps/install").header(header::CONTENT_TYPE, "application/octet-stream")
    }

    #[tokio::test]
    async fn install_serve_and_hot_refresh_widget() {
        let (state, dir) = test_state(None);
        let app = router(state.clone());
        let mut events = state.events.subscribe();

        // Register a widget instance before the app exists -> error tree.
        state
            .handle_shell_command(ShellCommand::AddWidget {
                instance_id: "w1".into(),
                app_id: Uuid::parse_str(TEST_APP_ID).unwrap(),
                widget_id: "w".into(),
                size: WidgetSize::Medium3x1,
            })
            .await;

        let bytes = valid_bundle();
        let sha = hex::encode(Sha256::digest(&bytes));
        let resp = app
            .clone()
            .oneshot(install_req().header(SHA256_HEADER, &sha).body(Body::from(bytes)).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = body_json(resp).await;
        assert_eq!(body["sha256"], sha);
        assert_eq!(body["widgets_refreshed"], 1);

        // The hot install re-rendered the widget with the real QuickJS bundle.
        let mut saw_real_tree = false;
        while let Ok(ev) = events.try_recv() {
            if let DaemonEvent::WidgetUpdated(snap) = ev {
                if let superbird_protocol::WidgetNode::Text { value, .. } = &snap.tree {
                    saw_real_tree |= value == "v1";
                }
            }
        }
        assert!(saw_real_tree, "expected WidgetUpdated with rendered QuickJS tree");

        let resp = app.clone().oneshot(Request::get("/api/apps").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(body_json(resp).await["apps"][0]["name"], "Test App");

        let resp = app
            .clone()
            .oneshot(Request::get(format!("/apps/{TEST_APP_ID}/")).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");

        let resp = app
            .clone()
            .oneshot(Request::get(format!("/apps/{TEST_APP_ID}/../../etc/passwd")).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(resp.status(), StatusCode::OK);

        // Re-install -> 200 + replaced.
        let bytes = valid_bundle();
        let resp = app.clone().oneshot(install_req().body(Body::from(bytes)).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["replaced"], true);

        let resp = app
            .clone()
            .oneshot(Request::delete(format!("/api/apps/{TEST_APP_ID}")).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn install_rejects_bad_bundles_and_auth() {
        let (state, dir) = test_state(Some("s3cret"));
        let app = router(state);

        let bytes = valid_bundle();
        let resp = app.clone().oneshot(install_req().body(Body::from(bytes.clone())).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .clone()
            .oneshot(
                install_req()
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .header(SHA256_HEADER, "00")
                    .body(Body::from(bytes))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body_json(resp).await["error"].as_str().unwrap().contains("SHA-256"));

        let manifest = manifest_json();
        let broken = build_zip(&[("manifest.json", &manifest)]);
        let resp = app
            .clone()
            .oneshot(
                install_req()
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::from(broken))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let too_big = vec![0u8; 2 * 1024 * 1024];
        let resp = app
            .oneshot(
                install_req()
                    .header(header::AUTHORIZATION, "Bearer s3cret")
                    .body(Body::from(too_big))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn admin_routes_need_the_token_and_public_ones_do_not() {
        let token = "t".repeat(64);
        let (state, dir) = test_state(Some(&token));
        let app = router(state.clone());
        let send = |req: Request<Body>| app.clone().oneshot(req);
        let auth = format!("Bearer {token}");
        let id = Uuid::nil();

        // Admin: rejected without the token.
        for (method, path) in [
            ("GET", "/api/media/status".to_string()),
            ("GET", format!("/api/apps/{id}/config")),
            ("PUT", format!("/api/apps/{id}/kv")),
            ("GET", "/api/shell/ws".to_string()),
            ("POST", "/api/ota/reboot".to_string()),
            ("POST", "/api/dev/input".to_string()),
            ("POST", "/api/bluetooth/discoverable".to_string()),
            ("POST", "/api/spotify/logout".to_string()),
            ("DELETE", format!("/api/apps/{id}")),
        ] {
            let req = Request::builder().method(method).uri(&path).body(Body::empty()).unwrap();
            assert_eq!(send(req).await.unwrap().status(), StatusCode::UNAUTHORIZED, "{method} {path}");
            let wrong = Request::builder()
                .method(method)
                .uri(&path)
                .header(header::AUTHORIZATION, format!("Bearer {}", "x".repeat(64)))
                .body(Body::empty())
                .unwrap();
            assert_eq!(send(wrong).await.unwrap().status(), StatusCode::UNAUTHORIZED, "{method} {path} wrong token");
        }

        // Admin: accepted with it.
        let ok = Request::get("/api/media/status").header(header::AUTHORIZATION, &auth).body(Body::empty()).unwrap();
        assert_eq!(send(ok).await.unwrap().status(), StatusCode::OK);

        // Public: no token needed.
        for path in ["/api/health", "/api/apps", "/setup", "/api/cast/status", "/api/ota/status", "/cast"] {
            let req = Request::get(path).body(Body::empty()).unwrap();
            assert_eq!(send(req).await.unwrap().status(), StatusCode::OK, "{path}");
        }

        // The owner gets the token once, from a successful setup.
        let code = state.onboarding.state(superbird_protocol::NetworkLink::Usb).await.setup_code;
        let setup = Request::post("/api/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "code": code }).to_string()))
            .unwrap();
        let resp = send(setup).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["admin_token"], json!(token));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn setup_page_applies_choices_with_the_screen_code() {
        let (state, dir) = test_state(None);
        let app = router(state.clone());
        let code = state.onboarding.state(superbird_protocol::NetworkLink::Usb).await.setup_code;
        assert_eq!(code.len(), 6);

        let page = app.clone().oneshot(Request::get("/setup").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(page.status(), StatusCode::OK);

        let post = |body: serde_json::Value| {
            Request::post("/api/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let wrong = app.clone().oneshot(post(json!({"code": "ZZZZZZ", "city": "X"}))).await.unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        assert!(crate::today::weather_config(&dir).is_none(), "nothing applied on a wrong code");

        let ok = app
            .clone()
            .oneshot(post(json!({"code": code.to_lowercase(), "timezone": "America/Chicago", "city": "Manvel, TX", "units": "C"})))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(body_json(ok).await["ok"], json!(true));
        let cfg = crate::today::weather_config(&dir).unwrap();
        assert_eq!((cfg.city.as_str(), cfg.unit.as_str()), ("Manvel, TX", "C"));
        assert!(state.onboarding.is_done().await);

        let again = app.oneshot(post(json!({"code": code}))).await.unwrap();
        assert_eq!(again.status(), StatusCode::CONFLICT);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn user_activity_wakes_a_sleeping_display() {
        let (state, dir) = test_state(None);
        let mut events = state.events.subscribe();

        state.handle_shell_command(ShellCommand::SleepDisplay).await;
        assert!(state.display.is_asleep());
        assert!(!state.system_status().await.display_on);

        state.handle_shell_command(ShellCommand::UserActivity).await;
        assert!(!state.display.is_asleep());
        let status = state.system_status().await;
        assert!(status.display_on);
        assert!(status.brightness_pct > 0);

        // The shell is told the screen is back on.
        let mut saw_on = false;
        while let Ok(ev) = events.try_recv() {
            if let DaemonEvent::SystemStatus(s) = ev {
                saw_on |= s.display_on;
            }
        }
        assert!(saw_on);

        // Activity while already awake changes nothing and emits nothing.
        state.handle_shell_command(ShellCommand::UserActivity).await;
        assert!(events.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn media_status_and_spotify_phone_link() {
        let (state, dir) = test_state(None);
        let app = router(state.clone());

        let resp = app
            .clone()
            .oneshot(Request::get("/api/media/status").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["bridge"]["active_source"], "local_fallback");
        assert_eq!(body["bridge"]["avrcp"]["connected"], false);

        let get = |uri: String| app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap());
        // Logging in needs the one-time link code from the device screen.
        let resp = get("/api/spotify/login".into()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = get("/api/spotify/link?code=ABC123".into()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        state.handle_shell_command(ShellCommand::SpotifyLinkStart).await;
        let url = state.media_bridge.spotify.status().await.link_url.unwrap();
        assert!(url.contains("/spotify?code="), "{url}");
        let code = url.rsplit('=').next().unwrap().to_string();

        let page = get(format!("/spotify?code={code}")).await.unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        let info = get(format!("/api/spotify/link?code={code}")).await.unwrap();
        assert_eq!(info.status(), StatusCode::OK);

        // With a code but no client ID yet, the login can't start.
        let resp = get(format!("/api/spotify/login?code={code}")).await.unwrap();
        let configured = state.media_bridge.spotify.status().await.configured;
        if !configured {
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        }

        let save = |body: serde_json::Value| {
            app.clone().oneshot(
                Request::post("/api/spotify/link")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
        };
        let bad = save(json!({"code": code, "client_id": "short", "redirect_uri": "https://relay.example/cb/"})).await.unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        let ok = save(json!({"code": code, "client_id": "0123456789abcdef0123456789abcdef", "redirect_uri": "https://relay.example/cb/"}))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let login_url = body_json(ok).await["login_url"].as_str().unwrap().to_string();

        let resp = app
            .clone()
            .oneshot(Request::get(login_url).header(header::HOST, "192.168.44.2:8891").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        let location = resp.headers()[header::LOCATION].to_str().unwrap().to_string();
        assert!(location.starts_with("https://accounts.spotify.com/authorize?"), "{location}");
        let pairs: std::collections::HashMap<String, String> =
            url::Url::parse(&location).unwrap().query_pairs().into_owned().collect();
        assert_eq!(pairs["redirect_uri"], "https://relay.example/cb/");
        let origin = pairs["state"].split_once('.').unwrap().1.to_string();
        use base64::Engine;
        let origin = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(origin).unwrap();
        assert_eq!(origin, b"http://192.168.44.2:8891", "the relay forwards back to the address the phone used");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cast_remote_and_play_control_endpoints() {
        let (state, dir) = test_state(None);
        let app = router(state);

        let resp = app
            .clone()
            .oneshot(Request::get("/cast").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/cast/play")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"url":"https://youtu.be/jfKfPfyJRdk","title":"Lofi Girl"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["active"]["video_id"], "jfKfPfyJRdk");
        assert_eq!(body["is_playing"], true);

        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/cast/control")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"action":"stop"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert!(body["active"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dev_input_is_off_by_default() {
        assert!(!super::dev_input_enabled(None));
        assert!(!super::dev_input_enabled(Some("0")));
        assert!(super::dev_input_enabled(Some("1")));
    }
}
