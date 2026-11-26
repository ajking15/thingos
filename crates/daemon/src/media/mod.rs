//! Unified media bridge combining:
//!   1. **Spotify Web API (OAuth 2.0 PKCE)** — full Spotify control, artwork & Connect devices
//!   2. **BlueZ AVRCP (`org.bluez.MediaPlayer1`)** — offline iOS/Android Bluetooth Now Playing & controls
//!   3. **Local fallback** — keeps host dev mode interactive when neither backend is active

pub mod artwork;
pub mod avrcp;
pub mod cast;
pub mod spotify;

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use superbird_protocol::DaemonEvent;
use tokio::sync::{broadcast, Mutex};
use tracing::{debug, warn};

use self::artwork::ArtworkCache;
use self::avrcp::{AvrcpBridge, AvrcpPlayerSnapshot};
use self::spotify::{SpotifyBridge, SpotifyConfig, SpotifyStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaCommand {
    TogglePlay,
    #[allow(dead_code)]
    Play,
    #[allow(dead_code)]
    Pause,
    Next,
    Previous,
    SetVolume(u8),
    TransferDevice(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaSource {
    SpotifyWebApi,
    BluetoothAvrcp,
    LocalFallback,
}

#[derive(Debug, Clone, Serialize)]
pub struct AvrcpStatus {
    pub connected: bool,
    pub device_name: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaBridgeStatus {
    pub active_source: MediaSource,
    pub avrcp: AvrcpStatus,
    pub spotify: SpotifyStatus,
}

pub struct MediaBridge {
    pub avrcp: Arc<AvrcpBridge>,
    pub spotify: Arc<SpotifyBridge>,
    active_source: Mutex<MediaSource>,
}

impl MediaBridge {
    /// Initializes both media backends and starts background listeners that push
    /// `DaemonEvent::MediaUpdated` into `events` whenever the active source updates.
    pub fn start(
        spotify_cfg: SpotifyConfig,
        artwork_dir: PathBuf,
        media_state: Arc<Mutex<crate::state::DaemonState>>,
        events: broadcast::Sender<DaemonEvent>,
    ) -> Arc<Self> {
        let spotify = SpotifyBridge::new(spotify_cfg);
        let artwork = Arc::new(ArtworkCache::new(artwork_dir));
        let active_source = Mutex::new(MediaSource::LocalFallback);

        // We construct the bridge with a placeholder AVRCP callback wired via weak/Arc after spawn.
        let spotify_for_avrcp = spotify.clone();
        let state_for_avrcp = media_state.clone();
        let events_for_avrcp = events.clone();

        let avrcp = AvrcpBridge::spawn(move |snap: AvrcpPlayerSnapshot| {
            let spotify = spotify_for_avrcp.clone();
            let state = state_for_avrcp.clone();
            let events = events_for_avrcp.clone();
            tokio::spawn(async move {
                // Spotify Web API takes priority while it has active playback.
                if spotify.has_active_playback().await {
                    return;
                }
                if snap.is_connected() {
                    let media = snap.to_media_state();
                    state.lock().await.media = media.clone();
                    let _ = events.send(DaemonEvent::MediaUpdated(media));
                }
            });
        });

        let bridge = Arc::new(Self {
            avrcp,
            spotify,
            active_source,
        });

        let bridge_for_spotify = bridge.clone();
        let state_for_spotify = media_state;
        let events_for_spotify = events;
        bridge.spotify.spawn_poller(move |maybe_media, _device| {
            let bridge = bridge_for_spotify.clone();
            let state = state_for_spotify.clone();
            let events = events_for_spotify.clone();
            let artwork = artwork.clone();
            tokio::spawn(async move {
                match maybe_media {
                    Some(mut media) => {
                        // Give the native shell a local copy of the album art.
                        if let Some(url) = media.artwork_path.as_deref() {
                            media.artwork_file = artwork
                                .localize(url)
                                .await
                                .map(|p| p.display().to_string());
                        }
                        *bridge.active_source.lock().await = MediaSource::SpotifyWebApi;
                        state.lock().await.media = media.clone();
                        let _ = events.send(DaemonEvent::MediaUpdated(media));
                    }
                    None => {
                        // Fall back to AVRCP if a phone is connected over Bluetooth.
                        let avrcp_snap = bridge.avrcp.snapshot().await;
                        if avrcp_snap.is_connected() {
                            *bridge.active_source.lock().await = MediaSource::BluetoothAvrcp;
                            let media = avrcp_snap.to_media_state();
                            state.lock().await.media = media.clone();
                            let _ = events.send(DaemonEvent::MediaUpdated(media));
                        } else {
                            *bridge.active_source.lock().await = MediaSource::LocalFallback;
                        }
                    }
                }
            });
        });

        bridge
    }

    pub async fn status(&self) -> MediaBridgeStatus {
        let avrcp_snap = self.avrcp.snapshot().await;
        let spotify = self.spotify.status().await;
        let active_source = if self.spotify.has_active_playback().await {
            MediaSource::SpotifyWebApi
        } else if avrcp_snap.is_connected() {
            MediaSource::BluetoothAvrcp
        } else {
            *self.active_source.lock().await
        };
        MediaBridgeStatus {
            active_source,
            avrcp: AvrcpStatus {
                connected: avrcp_snap.is_connected(),
                device_name: avrcp_snap.device_name,
                status: avrcp_snap.status,
            },
            spotify,
        }
    }

    /// Dispatches a media control command to Spotify Web API (when authenticated & active)
    /// or BlueZ AVRCP (when connected). Returns `true` if a live backend handled it.
    pub async fn dispatch(&self, cmd: MediaCommand, currently_playing: bool) -> bool {
        if self.spotify.is_authenticated().await
            && (self.spotify.has_active_playback().await
                || matches!(cmd, MediaCommand::TransferDevice(_)))
        {
            match self.spotify.send_command(cmd.clone(), currently_playing).await {
                Ok(()) => {
                    debug!(?cmd, "Handled via Spotify Web API");
                    return true;
                }
                Err(err) => {
                    warn!(%err, ?cmd, "Spotify Web API command failed; trying AVRCP fallback");
                }
            }
        }

        if self.avrcp.send_command(cmd.clone()) {
            debug!(?cmd, "Handled via BlueZ AVRCP");
            return true;
        }

        false
    }
}
