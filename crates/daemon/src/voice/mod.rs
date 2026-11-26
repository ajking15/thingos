//! Push-to-talk voice assistant: passes the device mic to the phone's assistant (Siri /
//! Google Assistant) the way car kits do, over Bluetooth Hands-Free voice recognition.
//!
//! RAM budget (512 MB device): nothing audio-related is resident when idle. No PipeWire,
//! WirePlumber or oFono (an estimated 20–40 MB that would always be resident); superbirdd
//! speaks the small slice of HFP it needs itself. During a session the cost is one
//! short-lived `arecord` process (~1–2 MB) and a few KB of buffers in one worker thread,
//! all released when the session ends. Sessions are capped at 30 s.
//!
//! Behaviour notes:
//! - The hands-free profile is registered and connected only for the session, so the phone
//!   never routes *phone calls* to the Car Thing (which has no speaker).
//! - The assistant's spoken replies come back over the same link and are not audible on the
//!   device (no speaker). Commands still run; replies show on the phone.

pub mod audio;
pub mod hfp;
#[cfg(target_os = "linux")]
mod linux;

use std::sync::Arc;
use std::time::Duration;

use superbird_protocol::{DaemonEvent, VoicePhase, VoiceState};
use tokio::sync::{broadcast, watch, Mutex};
use tracing::{info, warn};

/// Longest a single voice session may run.
pub const MAX_SESSION: Duration = Duration::from_secs(30);
/// How long an error stays on screen before returning to idle.
const ERROR_LINGER: Duration = Duration::from_secs(4);

pub struct Voice {
    state: Mutex<VoiceState>,
    events: broadcast::Sender<DaemonEvent>,
    /// `true` asks the running session to stop.
    cancel: Mutex<Option<watch::Sender<bool>>>,
}

fn idle() -> VoiceState {
    VoiceState {
        phase: VoicePhase::Idle,
        level: 0.0,
        message: None,
    }
}

impl Voice {
    pub fn new(events: broadcast::Sender<DaemonEvent>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(idle()),
            events,
            cancel: Mutex::new(None),
        })
    }

    pub async fn state(&self) -> VoiceState {
        self.state.lock().await.clone()
    }

    /// Updates the state and tells the shell, skipping no-op updates.
    pub async fn set(&self, phase: VoicePhase, level: f32, message: Option<String>) {
        let next = VoiceState { phase, level, message };
        let mut s = self.state.lock().await;
        if *s != next {
            *s = next.clone();
            let _ = self.events.send(DaemonEvent::VoiceUpdated(next));
        }
    }

    /// Starts a session unless one is already running.
    pub async fn start(self: &Arc<Self>) {
        {
            let s = self.state.lock().await;
            if matches!(s.phase, VoicePhase::Connecting | VoicePhase::Listening) {
                return;
            }
        }
        let (tx, rx) = watch::channel(false);
        *self.cancel.lock().await = Some(tx);
        self.set(VoicePhase::Connecting, 0.0, None).await;
        let voice = self.clone();
        tokio::spawn(async move {
            let result = tokio::time::timeout(MAX_SESSION, run_session(voice.clone(), rx)).await;
            let outcome = match result {
                Ok(r) => r,
                Err(_) => {
                    info!("Voice session reached its time limit");
                    Ok(())
                }
            };
            *voice.cancel.lock().await = None;
            match outcome {
                Ok(()) => voice.set(VoicePhase::Idle, 0.0, None).await,
                Err(message) => {
                    warn!(%message, "Voice session failed");
                    voice.set(VoicePhase::Error, 0.0, Some(message)).await;
                    tokio::time::sleep(ERROR_LINGER).await;
                    if voice.state().await.phase == VoicePhase::Error {
                        voice.set(VoicePhase::Idle, 0.0, None).await;
                    }
                }
            }
        });
    }

    /// Asks the running session (if any) to stop.
    pub async fn stop(&self) {
        if let Some(tx) = self.cancel.lock().await.as_ref() {
            let _ = tx.send(true);
        }
    }
}

#[cfg(target_os = "linux")]
async fn run_session(voice: Arc<Voice>, cancel: watch::Receiver<bool>) -> Result<(), String> {
    linux::run_session(voice, cancel).await
}

/// Host dev: no Bluetooth or mic, so simulate a session to exercise the UI.
#[cfg(not(target_os = "linux"))]
async fn run_session(voice: Arc<Voice>, mut cancel: watch::Receiver<bool>) -> Result<(), String> {
    info!("Host dev: simulating a voice session (no Bluetooth hands-free here)");
    tokio::time::sleep(Duration::from_millis(800)).await;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    for i in 0..80u32 {
        tokio::select! {
            _ = tick.tick() => {
                let level = (0.35 + 0.3 * ((i as f32) * 0.7).sin().abs()).min(1.0);
                voice
                    .set(VoicePhase::Listening, level, Some("Simulated on this computer".into()))
                    .await;
            }
            _ = cancel.changed() => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Host dev: the simulated session runs and stops on request.
    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn session_lifecycle_and_stop() {
        let (tx, mut rx) = broadcast::channel(64);
        let voice = Voice::new(tx);
        voice.start().await;
        assert_eq!(voice.state().await.phase, VoicePhase::Connecting);
        voice.start().await; // ignored while running
        voice.stop().await;
        for _ in 0..200 {
            if voice.state().await.phase == VoicePhase::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(voice.state().await.phase, VoicePhase::Idle);
        let mut phases = Vec::new();
        while let Ok(DaemonEvent::VoiceUpdated(s)) = rx.try_recv() {
            phases.push(s.phase);
        }
        assert_eq!(phases.first(), Some(&VoicePhase::Connecting));
        assert_eq!(phases.last(), Some(&VoicePhase::Idle));
    }

    /// Linux without a usable Bluetooth stack (or without a paired phone): the session must
    /// fail with a readable reason instead of hanging, then return to idle.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn session_fails_gracefully_without_bluetooth() {
        let (tx, _rx) = broadcast::channel(64);
        let voice = Voice::new(tx);
        voice.start().await;
        let mut state = voice.state().await;
        for _ in 0..500 {
            state = voice.state().await;
            if state.phase == VoicePhase::Error {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state.phase, VoicePhase::Error, "{state:?}");
        assert!(state.message.as_deref().is_some_and(|m| !m.is_empty()));
    }
}
