use serde::{Deserialize, Serialize};

/// All physical controls on the Spotify Car Thing (Superbird).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareButton {
    /// Top preset buttons 1..4 (left to right)
    Top1,
    Top2,
    Top3,
    Top4,
    /// Smaller 5th top-right button (Control Center / Sleep)
    Top5,
    /// Center click of the large rotary dial
    DialClick,
    /// Circular Back button directly below the rotary dial
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressKind {
    Short,
    Long,
    Double,
}

/// Semantic hardware input events emitted by `superbirdd` from Linux `evdev`
/// (or keyboard/scroll simulation on macOS host dev).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Button {
        button: HardwareButton,
        kind: PressKind,
    },
    /// Rotary encoder tick delta (+1 = clockwise, -1 = counter-clockwise).
    DialRotate {
        delta: i32,
    },
    /// Global escape chord (e.g., 5 rapid Back/Top5 presses) to force-return Home.
    EmergencyHome,
}
