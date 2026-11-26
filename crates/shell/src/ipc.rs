//! Async IPC client bridging `superbird-shell` <-> `superbirdd` over the daemon's
//! `/api/shell/ws` WebSocket (JSON text frames: `DaemonEvent` in, `ShellCommand` out).

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use superbird_protocol::{DaemonEvent, ShellCommand};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

pub enum IpcNotice {
    Connected,
    Disconnected,
    Event(DaemonEvent),
}

/// Accepts either a full `ws://` URL or a bare `host:port` (legacy `SUPERBIRD_ADDR`).
pub fn shell_ws_url(addr: &str) -> String {
    if addr.starts_with("ws://") || addr.starts_with("wss://") {
        addr.to_string()
    } else {
        format!("ws://{addr}/api/shell/ws")
    }
}

/// Where the shell gets superbirdd's admin token (the shell WebSocket is an admin endpoint).
#[derive(Debug, Clone)]
pub struct TokenSource {
    /// `SUPERBIRD_ADMIN_TOKEN`, if set.
    pub value: Option<String>,
    /// The daemon's token file (`<state dir>/admin-token`), re-read on every connect because
    /// the daemon may create it after the shell starts.
    pub file: Option<PathBuf>,
}

impl TokenSource {
    pub fn read(&self) -> Option<String> {
        self.value.clone().filter(|t| !t.is_empty()).or_else(|| {
            let raw = std::fs::read_to_string(self.file.as_ref()?).ok()?;
            Some(raw.trim().to_string()).filter(|t| !t.is_empty())
        })
    }
}

/// Spawns a background Tokio runtime on its own thread so Slint's event loop stays 60fps.
/// Returns a sender for `ShellCommand`s; incoming `IpcNotice`s are forwarded to `on_notice`.
pub fn spawn_ipc_client<F>(addr: String, token: TokenSource, on_notice: F) -> mpsc::UnboundedSender<ShellCommand>
where
    F: Fn(IpcNotice) + Send + Sync + 'static,
{
    let url = shell_ws_url(&addr);
    let (tx, mut rx) = mpsc::unbounded_channel::<ShellCommand>();

    std::thread::Builder::new()
        .name("superbird-ipc".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    warn!(%err, "failed to create IPC tokio runtime");
                    return;
                }
            };

            rt.block_on(async move {
                let mut warned_auth = false;
                loop {
                    let mut request = match url.as_str().into_client_request() {
                        Ok(r) => r,
                        Err(err) => {
                            warn!(%err, %url, "Invalid superbirdd URL");
                            return;
                        }
                    };
                    match token.read().and_then(|t| format!("Bearer {t}").parse().ok()) {
                        Some(value) => {
                            request.headers_mut().insert("authorization", value);
                        }
                        None if !warned_auth => {
                            warn!(file = ?token.file, "No admin token yet; superbirdd will refuse the shell until it exists");
                            warned_auth = true;
                        }
                        None => {}
                    }
                    match tokio_tungstenite::connect_async(request).await {
                        Ok((socket, _)) => {
                            info!(%url, "Connected to superbirdd");
                            on_notice(IpcNotice::Connected);
                            let (mut sink, mut stream) = socket.split();

                            loop {
                                tokio::select! {
                                    msg = stream.next() => match msg {
                                        Some(Ok(Message::Text(raw))) => {
                                            match serde_json::from_str::<DaemonEvent>(&raw) {
                                                Ok(ev) => on_notice(IpcNotice::Event(ev)),
                                                Err(err) => warn!(%err, "Ignoring invalid DaemonEvent"),
                                            }
                                        }
                                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                        Some(Ok(_)) => {}
                                    },
                                    cmd = rx.recv() => {
                                        let Some(cmd) = cmd else {
                                            let _ = sink.send(Message::Close(None)).await;
                                            return;
                                        };
                                        if let Ok(payload) = serde_json::to_string(&cmd) {
                                            if sink.send(Message::Text(payload.into())).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }

                            warn!(%url, "Disconnected from superbirdd; retrying");
                            on_notice(IpcNotice::Disconnected);
                        }
                        Err(_) => {
                            // Drain any commands queued while disconnected so we don't leak memory.
                            while rx.try_recv().is_ok() {}
                        }
                    }

                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            });
        })
        .expect("failed to spawn superbird-ipc thread");

    tx
}

#[cfg(test)]
mod tests {
    use super::shell_ws_url;

    #[test]
    fn token_comes_from_env_value_then_file() {
        use super::TokenSource;
        let dir = std::env::temp_dir().join(format!("thingos-shell-tok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("admin-token");
        let src = TokenSource { value: None, file: Some(file.clone()) };
        assert_eq!(src.read(), None, "missing file");
        std::fs::write(&file, "abc123\n").unwrap();
        assert_eq!(src.read().as_deref(), Some("abc123"));
        let env = TokenSource { value: Some("fromenv".into()), file: Some(file) };
        assert_eq!(env.read().as_deref(), Some("fromenv"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn builds_ws_url_from_legacy_addr() {
        assert_eq!(shell_ws_url("127.0.0.1:8891"), "ws://127.0.0.1:8891/api/shell/ws");
        assert_eq!(shell_ws_url("ws://car:1/x"), "ws://car:1/x");
    }
}
