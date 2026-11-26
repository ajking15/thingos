//! Reports touch (and host-dev mouse/keyboard) activity to `superbirdd`.
//!
//! Hardware buttons and the dial go through the daemon, which resets the display idle timer
//! on every press. Touch goes Weston -> shell and never reaches the daemon, so without this
//! the screen could dim and sleep while someone is using it by touch.
//!
//! Like the daemon's hardware path, a press that lands while the backlight is off only wakes
//! the screen: the whole press (through its release) is swallowed so it cannot also tap
//! whatever is underneath.

use std::time::{Duration, Instant};

/// Minimum spacing between activity pings while the screen is on.
pub const PING_INTERVAL: Duration = Duration::from_secs(1);

/// Input classes the gate cares about (mapped from winit events in `main.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Touch started / mouse button pressed.
    PressStart,
    /// Touch moved, wheel scrolled, key pressed: activity, but not a new press.
    Activity,
    /// Touch ended or cancelled / mouse button released.
    PressEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// Send `ShellCommand::UserActivity` now.
    pub ping: bool,
    /// Do not let Slint process this event.
    pub swallow: bool,
}

#[derive(Debug, Default)]
pub struct ActivityGate {
    last_ping: Option<Instant>,
    swallowing: bool,
}

impl ActivityGate {
    pub fn on_input(&mut self, input: Input, display_on: bool, now: Instant) -> Decision {
        if self.swallowing {
            if input == Input::PressEnd {
                self.swallowing = false;
            }
            return Decision { ping: false, swallow: true };
        }
        if input == Input::PressStart && !display_on {
            self.swallowing = true;
            self.last_ping = Some(now);
            return Decision { ping: true, swallow: true };
        }
        let due = self
            .last_ping
            .is_none_or(|t| now.saturating_duration_since(t) >= PING_INTERVAL);
        let ping = due && input != Input::PressEnd;
        if ping {
            self.last_ping = Some(now);
        }
        Decision { ping, swallow: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_while_asleep_only_wakes() {
        let mut gate = ActivityGate::default();
        let t0 = Instant::now();
        let d = gate.on_input(Input::PressStart, false, t0);
        assert_eq!(d, Decision { ping: true, swallow: true });
        // The rest of that press is swallowed too, even once the screen reports on.
        assert!(gate.on_input(Input::Activity, true, t0).swallow);
        assert!(gate.on_input(Input::PressEnd, true, t0).swallow);
        // The next touch goes through normally.
        let d = gate.on_input(Input::PressStart, true, t0 + Duration::from_secs(2));
        assert_eq!(d, Decision { ping: true, swallow: false });
    }

    #[test]
    fn pings_are_throttled_while_awake() {
        let mut gate = ActivityGate::default();
        let t0 = Instant::now();
        assert!(gate.on_input(Input::PressStart, true, t0).ping);
        assert!(!gate.on_input(Input::Activity, true, t0 + Duration::from_millis(300)).ping);
        assert!(!gate.on_input(Input::PressEnd, true, t0 + Duration::from_millis(1500)).ping);
        assert!(gate.on_input(Input::Activity, true, t0 + Duration::from_millis(1100)).ping);
        // Nothing is swallowed while the screen is on.
        assert!(!gate.on_input(Input::PressStart, true, t0 + Duration::from_secs(3)).swallow);
    }
}
