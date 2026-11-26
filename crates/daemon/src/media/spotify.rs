//! Spotify Web API (OAuth 2.0 PKCE) media bridge.
//!
//! Uses official Spotify Web API endpoints (`accounts.spotify.com` + `api.spotify.com/v1/me/player`)
//! with Authorization Code + PKCE (no client secret required). Persists refresh tokens locally so
//! the Car Thing stays signed in across reboots, polls playback state, and executes playback +
//! Spotify Connect device-transfer commands.
//!
//! **Logging in from a device without a keyboard.** Spotify only accepts HTTPS (or loopback)
//! redirect URIs, and the phone can't reach the Car Thing's loopback. So the device shows a QR
//! code (Settings → Spotify) that opens `/spotify?code=…` on the phone over the tether. That
//! page takes the Spotify client ID (once) and starts the login with
//! `redirect_uri` = an HTTPS relay page the owner hosts (`docs/spotify-callback/index.html`,
//! e.g. on GitHub Pages). The OAuth `state` carries the device's address
//! (`<nonce>.<base64url(origin)>`), and the relay forwards `code` + `state` to
//! `<origin>/api/spotify/callback`, where the PKCE verifier stays on the device.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use superbird_protocol::MediaState;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use url::Url;

use super::MediaCommand;

pub const SPOTIFY_AUTHORIZE_URL: &str = "https://accounts.spotify.com/authorize";
pub const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
pub const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
pub const SPOTIFY_SCOPES: &str =
    "user-read-playback-state user-modify-playback-state user-read-currently-playing";

/// How long a Spotify link QR code stays valid.
pub const LINK_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone)]
pub struct SpotifyConfig {
    /// Defaults; the phone link page can override both (saved in `settings_file`).
    pub client_id: Option<String>,
    pub redirect_uri: String,
    pub token_file: PathBuf,
    pub settings_file: PathBuf,
    pub poll_interval: Duration,
}

impl SpotifyConfig {
    /// `state_dir` holds the token and settings files (/var/lib/thingos on device, ./data in
    /// host dev); `public_port` is superbirdd's public port, for the loopback redirect URI
    /// that works when the browser runs on the same machine (host dev).
    pub fn from_env(state_dir: &Path, public_port: u16) -> Self {
        let client_id = std::env::var("SPOTIFY_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let redirect_uri = std::env::var("SPOTIFY_REDIRECT_URI")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("http://127.0.0.1:{public_port}/api/spotify/callback"));
        let token_file = std::env::var("SUPERBIRD_SPOTIFY_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| state_dir.join("spotify-tokens.json"));
        let settings_file = token_file.with_file_name("spotify-settings.json");
        Self {
            client_id,
            redirect_uri,
            token_file,
            settings_file,
            poll_interval: Duration::from_secs(3),
        }
    }
}

/// Client ID and redirect URI entered on the phone link page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct SavedSettings {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
}

/// A Spotify client ID is 32 hex characters.
pub fn valid_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Redirect URIs Spotify accepts: HTTPS, or HTTP on a loopback address.
pub fn valid_redirect_uri(uri: &str) -> bool {
    match Url::parse(uri) {
        Ok(u) if u.scheme() == "https" => u.host_str().is_some(),
        Ok(u) if u.scheme() == "http" => matches!(u.host_str(), Some("127.0.0.1" | "[::1]")),
        _ => false,
    }
}

/// OAuth `state` carrying the device origin the relay should forward to.
pub fn encode_state(nonce: &str, origin: Option<&str>) -> String {
    match origin {
        Some(o) => format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(o.as_bytes())),
        None => nonce.to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpotifyTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_unix: u64,
    #[serde(default)]
    pub scope: String,
}

impl SpotifyTokens {
    pub fn is_expired(&self, now_unix: u64) -> bool {
        self.expires_at_unix <= now_unix.saturating_add(60)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpotifyDevice {
    pub id: Option<String>,
    pub is_active: bool,
    pub name: String,
    #[serde(rename = "type")]
    pub device_type: String,
    pub volume_percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpotifyStatus {
    pub configured: bool,
    pub authenticated: bool,
    pub active_device: Option<String>,
    pub redirect_uri: String,
    pub last_error: Option<String>,
    /// QR target while a link is in progress.
    pub link_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: u64,
    #[serde(default)]
    scope: String,
}

#[derive(Debug, Deserialize)]
pub struct SpotifyPlaybackResponse {
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub progress_ms: Option<u64>,
    pub device: Option<SpotifyDevice>,
    pub item: Option<SpotifyTrackItem>,
}

#[derive(Debug, Deserialize)]
pub struct SpotifyTrackItem {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub artists: Vec<SpotifyArtist>,
    pub album: Option<SpotifyAlbum>,
}

#[derive(Debug, Deserialize)]
pub struct SpotifyArtist {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct SpotifyAlbum {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub images: Vec<SpotifyImage>,
}

#[derive(Debug, Deserialize)]
pub struct SpotifyImage {
    pub url: String,
    #[serde(default)]
    pub width: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct DevicesResponse {
    devices: Vec<SpotifyDevice>,
}

impl SpotifyPlaybackResponse {
    pub fn to_media_state(&self) -> Option<MediaState> {
        let item = self.item.as_ref()?;
        let artist = item
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let (album, artwork_path) = match &item.album {
            Some(a) => {
                // Prefer a ~300px image for the 800x480 screen, falling back to first image.
                let art = a
                    .images
                    .iter()
                    .min_by_key(|img| img.width.unwrap_or(640).abs_diff(300))
                    .map(|img| img.url.clone());
                (a.name.clone(), art)
            }
            None => (String::new(), None),
        };
        let volume_pct = self
            .device
            .as_ref()
            .and_then(|d| d.volume_percent)
            .unwrap_or(50)
            .min(100);
        Some(MediaState {
            track_title: item.name.clone(),
            artist,
            album,
            artwork_path,
            artwork_file: None,
            is_playing: self.is_playing,
            position_ms: self.progress_ms.unwrap_or(0),
            duration_ms: item.duration_ms,
            volume_pct,
        })
    }
}

struct Inner {
    client_id: Option<String>,
    redirect_uri: String,
    /// One-time code for the phone link page, with its URL and creation time.
    link: Option<(String, String, std::time::Instant)>,
    tokens: Option<SpotifyTokens>,
    pending_pkce: HashMap<String, String>,
    active_device: Option<String>,
    has_active_playback: bool,
    last_error: Option<String>,
}

pub struct SpotifyBridge {
    config: SpotifyConfig,
    http: reqwest::Client,
    inner: Mutex<Inner>,
}

impl SpotifyBridge {
    pub fn new(config: SpotifyConfig) -> Arc<Self> {
        let loaded = load_tokens(&config.token_file).ok().flatten();
        if loaded.is_some() {
            info!(path = %config.token_file.display(), "Loaded persisted Spotify Web API tokens");
        }
        let saved: SavedSettings = fs::read_to_string(&config.settings_file)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let client_id = saved.client_id.filter(|c| valid_client_id(c)).or_else(|| config.client_id.clone());
        let redirect_uri = saved
            .redirect_uri
            .filter(|r| valid_redirect_uri(r))
            .unwrap_or_else(|| config.redirect_uri.clone());
        Arc::new(Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("reqwest client"),
            inner: Mutex::new(Inner {
                client_id,
                redirect_uri,
                link: None,
                tokens: loaded,
                pending_pkce: HashMap::new(),
                active_device: None,
                has_active_playback: false,
                last_error: None,
            }),
        })
    }

    /// Starts the background playback poller; calls `on_update(Some(state))` when Spotify has
    /// active playback and `on_update(None)` when playback stops or the user logs out.
    pub fn spawn_poller<F>(self: &Arc<Self>, on_update: F)
    where
        F: Fn(Option<MediaState>, Option<String>) + Send + Sync + 'static,
    {
        let bridge = self.clone();
        tokio::spawn(async move {
            let mut last_state: Option<MediaState> = None;
            loop {
                tokio::time::sleep(bridge.config.poll_interval).await;
                if !bridge.is_authenticated().await {
                    if last_state.take().is_some() {
                        on_update(None, None);
                    }
                    continue;
                }
                match bridge.fetch_playback().await {
                    Ok(Some((state, dev))) => {
                        let changed = last_state.as_ref() != Some(&state);
                        if changed {
                            last_state = Some(state.clone());
                            on_update(Some(state), dev);
                        }
                    }
                    Ok(None) => {
                        if last_state.take().is_some() {
                            on_update(None, None);
                        }
                    }
                    Err(err) => {
                        debug!(%err, "Spotify Web API poll failed");
                        let mut g = bridge.inner.lock().await;
                        g.last_error = Some(err.to_string());
                    }
                }
            }
        });
    }

    pub async fn status(&self) -> SpotifyStatus {
        let mut g = self.inner.lock().await;
        if g.link.as_ref().is_some_and(|(_, _, at)| at.elapsed() > LINK_TTL) {
            g.link = None;
        }
        SpotifyStatus {
            configured: g.client_id.is_some(),
            authenticated: g.tokens.is_some(),
            active_device: g.active_device.clone(),
            redirect_uri: g.redirect_uri.clone(),
            last_error: g.last_error.clone(),
            link_url: g.link.as_ref().map(|(_, url, _)| url.clone()),
        }
    }

    pub async fn is_authenticated(&self) -> bool {
        let g = self.inner.lock().await;
        g.client_id.is_some() && g.tokens.is_some()
    }

    pub async fn client_id(&self) -> Option<String> {
        self.inner.lock().await.client_id.clone()
    }

    pub async fn redirect_uri(&self) -> String {
        self.inner.lock().await.redirect_uri.clone()
    }

    /// Saves the client ID and/or redirect URI from the phone link page.
    pub async fn configure(&self, client_id: Option<&str>, redirect_uri: Option<&str>) -> Result<()> {
        let client_id = client_id.map(str::trim).filter(|c| !c.is_empty());
        let redirect_uri = redirect_uri.map(str::trim).filter(|r| !r.is_empty());
        if let Some(c) = client_id {
            if !valid_client_id(c) {
                bail!("A Spotify client ID is 32 letters and numbers (from developer.spotify.com).");
            }
        }
        if let Some(r) = redirect_uri {
            if !valid_redirect_uri(r) {
                bail!("The redirect URI must start with https:// (Spotify only accepts HTTPS).");
            }
        }
        let mut g = self.inner.lock().await;
        if let Some(c) = client_id {
            if g.client_id.as_deref() != Some(c) {
                // Tokens belong to the old client ID.
                g.tokens = None;
                let _ = fs::remove_file(&self.config.token_file);
            }
            g.client_id = Some(c.to_string());
        }
        if let Some(r) = redirect_uri {
            g.redirect_uri = r.to_string();
        }
        let saved = SavedSettings { client_id: g.client_id.clone(), redirect_uri: Some(g.redirect_uri.clone()) };
        if let Some(parent) = self.config.settings_file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&self.config.settings_file, serde_json::to_string_pretty(&saved)?)?;
        Ok(())
    }

    /// Starts a link: a fresh one-time code whose page URL the device shows as a QR code.
    /// `page_url` builds the URL from the code.
    pub async fn link_start(&self, page_url: impl FnOnce(&str) -> String) -> String {
        let code = crate::onboarding::new_code();
        let url = page_url(&code);
        self.inner.lock().await.link = Some((code, url.clone(), std::time::Instant::now()));
        url
    }

    pub async fn link_cancel(&self) {
        self.inner.lock().await.link = None;
    }

    /// Whether `code` is the current, unexpired link code.
    pub async fn link_code_ok(&self, code: &str) -> bool {
        let g = self.inner.lock().await;
        g.link
            .as_ref()
            .is_some_and(|(c, _, at)| at.elapsed() <= LINK_TTL && crate::onboarding::code_matches(c, code))
    }

    pub async fn has_active_playback(&self) -> bool {
        self.inner.lock().await.has_active_playback
    }

    /// Begins an OAuth 2.0 PKCE login and returns the Spotify authorize URL to open in a browser.
    /// `origin` (e.g. `http://192.168.1.20:8891`) is where the HTTPS relay should forward the
    /// result; `None` when the redirect URI points straight at the device (loopback).
    pub async fn start_auth(&self, origin: Option<&str>) -> Result<String> {
        let verifier = generate_code_verifier();
        let challenge = code_challenge_s256(&verifier);
        let state = encode_state(&generate_random_urlsafe(16), origin);

        let (client_id, redirect_uri) = {
            let mut g = self.inner.lock().await;
            let client_id = g.client_id.clone().context("Add your Spotify client ID first")?;
            if g.pending_pkce.len() > 16 {
                g.pending_pkce.clear();
            }
            g.pending_pkce.insert(state.clone(), verifier);
            (client_id, g.redirect_uri.clone())
        };

        build_authorize_url(&client_id, &redirect_uri, &state, &challenge)
    }

    /// Exchanges the OAuth callback `code` + `state` for access & refresh tokens.
    pub async fn finish_auth(&self, code: &str, state: &str) -> Result<()> {
        let (client_id, redirect_uri, verifier) = {
            let mut g = self.inner.lock().await;
            let verifier = g
                .pending_pkce
                .remove(state)
                .context("This login link expired. Start again from the Car Thing's Settings.")?;
            (g.client_id.clone().context("No Spotify client ID")?, g.redirect_uri.clone(), verifier)
        };
        let client_id = client_id.as_str();

        let resp = self
            .http
            .post(SPOTIFY_TOKEN_URL)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", client_id),
                ("code_verifier", verifier.as_str()),
            ])
            .send()
            .await
            .context("failed contacting Spotify token endpoint")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Spotify token exchange failed ({status}): {body}");
        }

        let payload: TokenEndpointResponse = resp.json().await?;
        let refresh = payload
            .refresh_token
            .context("Spotify did not return a refresh_token")?;
        let tokens = SpotifyTokens {
            access_token: payload.access_token,
            refresh_token: refresh,
            expires_at_unix: now_unix().saturating_add(payload.expires_in),
            scope: payload.scope,
        };
        save_tokens(&self.config.token_file, &tokens)?;

        let mut g = self.inner.lock().await;
        g.tokens = Some(tokens);
        g.last_error = None;
        g.link = None;
        info!("Spotify Web API OAuth PKCE authentication complete");
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        {
            let mut g = self.inner.lock().await;
            g.tokens = None;
            g.active_device = None;
            g.has_active_playback = false;
            g.last_error = None;
        }
        if self.config.token_file.exists() {
            let _ = fs::remove_file(&self.config.token_file);
        }
        Ok(())
    }

    async fn valid_access_token(&self) -> Result<String> {
        let client_id = self.client_id().await.context("No Spotify client ID")?;
        let client_id = client_id.as_str();

        let (current, needs_refresh) = {
            let g = self.inner.lock().await;
            let t = g.tokens.clone().context("not authenticated with Spotify")?;
            let expired = t.is_expired(now_unix());
            (t, expired)
        };

        if !needs_refresh {
            return Ok(current.access_token);
        }

        debug!("Refreshing Spotify Web API access token");
        let resp = self
            .http
            .post(SPOTIFY_TOKEN_URL)
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", current.refresh_token.as_str()),
                ("client_id", client_id),
            ])
            .send()
            .await
            .context("Spotify token refresh request failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Spotify token refresh failed ({status}): {body}");
        }

        let payload: TokenEndpointResponse = resp.json().await?;
        let updated = SpotifyTokens {
            access_token: payload.access_token,
            refresh_token: payload.refresh_token.unwrap_or(current.refresh_token),
            expires_at_unix: now_unix().saturating_add(payload.expires_in),
            scope: if payload.scope.is_empty() {
                current.scope
            } else {
                payload.scope
            },
        };
        save_tokens(&self.config.token_file, &updated)?;
        let token = updated.access_token.clone();
        self.inner.lock().await.tokens = Some(updated);
        Ok(token)
    }

    pub async fn fetch_playback(&self) -> Result<Option<(MediaState, Option<String>)>> {
        let token = self.valid_access_token().await?;
        let resp = self
            .http
            .get(format!("{SPOTIFY_API_BASE}/me/player"))
            .bearer_auth(&token)
            .send()
            .await?;

        if resp.status() == StatusCode::NO_CONTENT {
            let mut g = self.inner.lock().await;
            g.has_active_playback = false;
            g.active_device = None;
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("GET /me/player returned {}", resp.status());
        }

        let playback: SpotifyPlaybackResponse = resp.json().await?;
        let device_name = playback.device.as_ref().map(|d| d.name.clone());
        let state = playback.to_media_state();
        {
            let mut g = self.inner.lock().await;
            g.has_active_playback = state.is_some();
            g.active_device = device_name.clone();
            g.last_error = None;
        }
        Ok(state.map(|s| (s, device_name)))
    }

    pub async fn list_devices(&self) -> Result<Vec<SpotifyDevice>> {
        let token = self.valid_access_token().await?;
        let resp = self
            .http
            .get(format!("{SPOTIFY_API_BASE}/me/player/devices"))
            .bearer_auth(&token)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("GET /me/player/devices returned {}", resp.status());
        }
        let data: DevicesResponse = resp.json().await?;
        Ok(data.devices)
    }

    pub async fn send_command(&self, cmd: MediaCommand, currently_playing: bool) -> Result<()> {
        let token = self.valid_access_token().await?;
        let req = match cmd {
            MediaCommand::TogglePlay => {
                let path = if currently_playing { "pause" } else { "play" };
                self.http.put(format!("{SPOTIFY_API_BASE}/me/player/{path}"))
            }
            MediaCommand::Play => self.http.put(format!("{SPOTIFY_API_BASE}/me/player/play")),
            MediaCommand::Pause => self.http.put(format!("{SPOTIFY_API_BASE}/me/player/pause")),
            MediaCommand::Next => self.http.post(format!("{SPOTIFY_API_BASE}/me/player/next")),
            MediaCommand::Previous => self.http.post(format!("{SPOTIFY_API_BASE}/me/player/previous")),
            MediaCommand::SetVolume(pct) => self
                .http
                .put(format!("{SPOTIFY_API_BASE}/me/player/volume"))
                .query(&[("volume_percent", pct.min(100))]),
            MediaCommand::TransferDevice(device_id) => self
                .http
                .put(format!("{SPOTIFY_API_BASE}/me/player"))
                .json(&serde_json::json!({ "device_ids": [device_id], "play": true })),
        };
        let resp = req.bearer_auth(&token).header("content-length", "0").send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!(%status, %body, "Spotify Web API command rejected");
            bail!("Spotify API returned {status}: {body}");
        }
        Ok(())
    }
}

pub fn generate_random_urlsafe(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn generate_code_verifier() -> String {
    // 48 random bytes -> 64 URL-safe chars (RFC 7636 allows 43..=128).
    generate_random_urlsafe(48)
}

pub fn code_challenge_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn build_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> Result<String> {
    let mut url = Url::parse(SPOTIFY_AUTHORIZE_URL)?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("state", state)
        .append_pair("scope", SPOTIFY_SCOPES)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", code_challenge);
    Ok(url.into())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_tokens(path: &Path) -> Result<Option<SpotifyTokens>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)?;
    Ok(Some(serde_json::from_str(&raw)?))
}

fn save_tokens(path: &Path, tokens: &SpotifyTokens) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(tokens)?;
    fs::write(path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        // RFC 7636 Appendix B test vector.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            code_challenge_s256(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn builds_valid_authorize_url() {
        let url = build_authorize_url(
            "cid123",
            "http://127.0.0.1:8891/api/spotify/callback",
            "st_abc",
            "chal_xyz",
        )
        .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let pairs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs["client_id"], "cid123");
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["code_challenge"], "chal_xyz");
        assert_eq!(pairs["state"], "st_abc");
    }

    #[test]
    fn parses_playback_response_into_media_state() {
        let raw = r#"{
            "is_playing": true,
            "progress_ms": 51200,
            "device": { "id": "dev1", "is_active": true, "name": "iPhone", "type": "Smartphone", "volume_percent": 72 },
            "item": {
                "name": "Dive",
                "duration_ms": 499000,
                "artists": [{ "name": "Tycho" }, { "name": "Saint Sinner" }],
                "album": {
                    "name": "Dive",
                    "images": [
                        { "url": "https://img/640.jpg", "width": 640 },
                        { "url": "https://img/300.jpg", "width": 300 },
                        { "url": "https://img/64.jpg", "width": 64 }
                    ]
                }
            }
        }"#;
        let parsed: SpotifyPlaybackResponse = serde_json::from_str(raw).unwrap();
        let media = parsed.to_media_state().unwrap();
        assert_eq!(media.track_title, "Dive");
        assert_eq!(media.artist, "Tycho, Saint Sinner");
        assert_eq!(media.album, "Dive");
        assert_eq!(media.artwork_path.as_deref(), Some("https://img/300.jpg"));
        assert_eq!(media.volume_pct, 72);
        assert!(media.is_playing);
    }

    #[test]
    fn validates_client_ids_redirects_and_state() {
        assert!(valid_client_id("0123456789abcdef0123456789ABCDEF"));
        assert!(!valid_client_id("short"));
        assert!(valid_redirect_uri("https://me.github.io/thingos/spotify-callback/"));
        assert!(valid_redirect_uri("http://127.0.0.1:8891/api/spotify/callback"));
        assert!(!valid_redirect_uri("http://192.168.1.20:8891/api/spotify/callback"), "Spotify rejects plain HTTP");
        let st = encode_state("abc", Some("http://192.168.44.2:8891"));
        let (nonce, origin) = st.split_once('.').unwrap();
        assert_eq!(nonce, "abc");
        assert_eq!(URL_SAFE_NO_PAD.decode(origin).unwrap(), b"http://192.168.44.2:8891");
        assert_eq!(encode_state("abc", None), "abc");
    }

    #[tokio::test]
    async fn phone_link_flow_saves_settings_and_builds_login() {
        let dir = std::env::temp_dir().join(format!("spotify-link-{}", uuid::Uuid::now_v7()));
        let mut cfg = SpotifyConfig::from_env(&dir, 8891);
        cfg.client_id = None;
        let bridge = SpotifyBridge::new(cfg.clone());
        assert!(!bridge.status().await.configured);
        assert!(bridge.start_auth(None).await.is_err(), "no client ID yet");

        let url = bridge.link_start(|code| format!("http://10.0.0.2:8891/spotify?code={code}")).await;
        let code = url.rsplit('=').next().unwrap().to_string();
        assert!(bridge.link_code_ok(&code.to_lowercase()).await);
        assert!(!bridge.link_code_ok("WRONG1").await);
        assert_eq!(bridge.status().await.link_url.as_deref(), Some(url.as_str()));

        assert!(bridge.configure(Some("nope"), None).await.is_err());
        assert!(bridge.configure(None, Some("http://10.0.0.2/cb")).await.is_err());
        bridge
            .configure(Some("0123456789abcdef0123456789abcdef"), Some("https://relay.example/cb/"))
            .await
            .unwrap();
        let login = bridge.start_auth(Some("http://10.0.0.2:8891")).await.unwrap();
        let pairs: HashMap<_, _> = Url::parse(&login).unwrap().query_pairs().into_owned().collect();
        assert_eq!(pairs["redirect_uri"], "https://relay.example/cb/");
        assert!(pairs["state"].contains('.'));

        // Settings survive a restart.
        let again = SpotifyBridge::new(cfg);
        assert!(again.status().await.configured);
        assert_eq!(again.redirect_uri().await, "https://relay.example/cb/");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn persists_and_reloads_tokens() {
        let dir = std::env::temp_dir().join(format!("spotify-tok-{}", uuid::Uuid::now_v7()));
        let file = dir.join("tokens.json");
        let tok = SpotifyTokens {
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at_unix: 9999999999,
            scope: SPOTIFY_SCOPES.into(),
        };
        save_tokens(&file, &tok).unwrap();
        assert_eq!(load_tokens(&file).unwrap(), Some(tok));
        let _ = fs::remove_dir_all(dir);
    }
}
