use serde::{Deserialize, Serialize};

/// Supported logical grid spans on the 6x2 homescreen widget grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidgetSize {
    #[serde(rename = "2x1")]
    Small2x1,
    #[serde(rename = "3x1")]
    Medium3x1,
    #[serde(rename = "4x1")]
    Wide4x1,
    #[serde(rename = "6x1")]
    Banner6x1,
    #[serde(rename = "3x2")]
    Large3x2,
}

impl WidgetSize {
    pub const ALL: [WidgetSize; 5] = [
        Self::Small2x1,
        Self::Medium3x1,
        Self::Wide4x1,
        Self::Banner6x1,
        Self::Large3x2,
    ];

    /// Human-readable grid span label (matches the serde representation).
    pub fn label(self) -> &'static str {
        match self {
            Self::Small2x1 => "2x1",
            Self::Medium3x1 => "3x1",
            Self::Wide4x1 => "4x1",
            Self::Banner6x1 => "6x1",
            Self::Large3x2 => "3x2",
        }
    }

    pub fn cols(self) -> u8 {
        match self {
            Self::Small2x1 => 2,
            Self::Medium3x1 | Self::Large3x2 => 3,
            Self::Wide4x1 => 4,
            Self::Banner6x1 => 6,
        }
    }

    pub fn rows(self) -> u8 {
        match self {
            Self::Large3x2 => 2,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetTextStyle {
    Display,
    Title,
    Subtitle,
    Body,
    Caption,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetColor {
    Primary,
    Muted,
    Accent,
    Amber,
    Emerald,
    Rose,
}

/// Declarative WidgetKit-style UI tree emitted by QuickJS widget workers
/// and rendered natively at 60fps by `superbird-shell` (zero WebViews).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WidgetNode {
    Column {
        #[serde(default)]
        gap: u16,
        children: Vec<WidgetNode>,
    },
    Row {
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        space_between: bool,
        children: Vec<WidgetNode>,
    },
    Text {
        value: String,
        #[serde(default = "default_text_style")]
        style: WidgetTextStyle,
        #[serde(default = "default_color")]
        color: WidgetColor,
    },
    Icon {
        name: String,
        #[serde(default = "default_color")]
        color: WidgetColor,
    },
    Progress {
        /// 0.0 to 1.0
        value: f32,
        #[serde(default = "default_color")]
        color: WidgetColor,
    },
    Toggle {
        icon: String,
        active: bool,
        action: String,
    },
    /// A pressable button. Give it a `label`, an `icon`, or both; an icon-only button
    /// renders as a compact square.
    Button {
        #[serde(default)]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        action: String,
    },
    /// Square album art of the track currently playing (placeholder when there is none).
    /// It deliberately takes no path: the shell resolves it from its own media state, so
    /// widgets can show artwork without being able to make the shell read arbitrary files.
    Artwork {
        #[serde(default = "default_artwork_size")]
        size: u16,
    },
    Spacer,
}

fn default_artwork_size() -> u16 {
    64
}

fn default_text_style() -> WidgetTextStyle {
    WidgetTextStyle::Body
}

fn default_color() -> WidgetColor {
    WidgetColor::Primary
}
