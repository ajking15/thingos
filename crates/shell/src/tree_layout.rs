//! Flattens a recursive [`WidgetNode`] tree into absolutely positioned primitives.
//!
//! Slint cannot instantiate components recursively, so instead of mapping the tree 1:1
//! onto nested Slint elements we run a tiny flexbox-style layout pass here (in Rust) and
//! hand the UI a flat list of leaf primitives (text, icon, progress, toggle, button) with
//! pixel rectangles relative to the widget's content area. Containers (`row`, `column`)
//! and `spacer` only affect geometry and never appear in the output.

use superbird_protocol::{WidgetColor, WidgetNode, WidgetTextStyle};

pub const ICON_SIZE: f32 = 24.0;
pub const TOGGLE_W: f32 = 56.0;
pub const TOGGLE_H: f32 = 32.0;
pub const BUTTON_H: f32 = 32.0;
pub const BUTTON_PAD_X: f32 = 14.0;
/// Icon size inside a button (must match the Slint `WidgetTreeView` button rendering).
pub const BUTTON_ICON: f32 = 16.0;
pub const PROGRESS_H: f32 = 6.0;
pub const PROGRESS_MIN_W: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimKind {
    Text,
    Icon,
    Progress,
    Toggle,
    Button,
    Artwork,
}

/// A positioned leaf ready to be drawn. Coordinates are logical pixels relative to the
/// top-left of the widget content area.
#[derive(Debug, Clone, PartialEq)]
pub struct Prim {
    pub kind: PrimKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Text value, button label, or the fallback letter for an unknown icon name.
    pub text: String,
    /// Canonical bundled icon id (see [`icon_id`]); empty when the primitive has no
    /// icon or the requested name is unknown.
    pub icon: String,
    pub color: WidgetColor,
    pub style: WidgetTextStyle,
    pub value: f32,
    pub active: bool,
    pub action: String,
}

impl Prim {
    fn new(kind: PrimKind, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            kind,
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
            text: String::new(),
            icon: String::new(),
            color: WidgetColor::Primary,
            style: WidgetTextStyle::Body,
            value: 0.0,
            active: false,
            action: String::new(),
        }
    }
}

pub fn font_size(style: WidgetTextStyle) -> f32 {
    match style {
        WidgetTextStyle::Display => 38.0,
        WidgetTextStyle::Title => 20.0,
        WidgetTextStyle::Subtitle => 15.0,
        WidgetTextStyle::Body => 13.0,
        WidgetTextStyle::Caption => 11.0,
        WidgetTextStyle::Mono => 13.0,
    }
}

pub fn font_weight(style: WidgetTextStyle) -> i32 {
    match style {
        WidgetTextStyle::Display | WidgetTextStyle::Title | WidgetTextStyle::Caption => 600,
        WidgetTextStyle::Subtitle => 500,
        WidgetTextStyle::Body | WidgetTextStyle::Mono => 400,
    }
}

fn line_height(style: WidgetTextStyle) -> f32 {
    (font_size(style) * 1.25).ceil()
}

/// Approximate advance width. The real shaper is in Slint; text primitives elide, so an
/// estimate is enough to distribute space sensibly.
fn text_width(value: &str, style: WidgetTextStyle) -> f32 {
    let factor = match style {
        WidgetTextStyle::Mono => 0.62,
        WidgetTextStyle::Caption => 0.62, // captions are usually uppercase
        _ => 0.56,
    };
    (value.chars().count() as f32 * font_size(style) * factor).ceil()
}

/// Every icon bundled in `ui/icons/<id>.svg`. Must match the `SbIcon` component in
/// `ui/common.slint` and `IconName` in `packages/widget-sdk/index.ts`.
pub const ICON_IDS: [&str; 44] = [
    "bluetooth", "bulb", "calendar", "cast", "check", "chevron-left", "clock", "close", "cloud", "cloud-sun",
    "dot", "drop", "fan", "globe", "grid", "heart", "home", "lock", "mic", "minus", "move", "music", "next",
    "pause", "phone", "play", "plus", "power", "prev", "rain", "refresh", "resize", "settings", "snow",
    "speaker", "star", "sun", "thermometer", "unlock", "usb", "volume", "volume-off", "wifi", "wind",
];

/// Resolves a WidgetKit-style icon name (including common aliases) to a bundled icon id.
pub fn icon_id(name: &str) -> Option<&'static str> {
    let canonical = match name.trim().to_ascii_lowercase().as_str() {
        "light" | "lights" | "lamp" | "bulb" => "bulb",
        "brightness" | "sun" => "sun",
        "weather" | "cloud-sun" | "partly-cloudy" => "cloud-sun",
        "umbrella" | "rain" => "rain",
        "previous" | "prev" | "back" => "prev",
        "next" | "skip" | "forward" => "next",
        "note" | "music" => "music",
        "x" | "close" => "close",
        "add" | "plus" => "plus",
        "house" | "home" => "home",
        "temp" | "thermostat" | "thermometer" => "thermometer",
        "time" | "clock" => "clock",
        "apps" | "grid" => "grid",
        "gear" | "settings" | "sliders" => "settings",
        "volume-mute" | "mute" | "volume-off" => "volume-off",
        "volume" | "sound" => "volume",
        "smartphone" | "mobile" | "phone" => "phone",
        "reload" | "sync" | "refresh" => "refresh",
        "humidity" | "water" | "drop" => "drop",
        "date" | "calendar" => "calendar",
        "microphone" | "voice" | "mic" => "mic",
        "internet" | "network" | "globe" => "globe",
        other => return ICON_IDS.iter().copied().find(|id| *id == other),
    };
    Some(canonical)
}

/// Letter shown when an icon name is not in the bundled set, so a widget that asks
/// for an unknown icon still renders something readable instead of a blank.
pub fn icon_fallback(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

fn set_icon(p: &mut Prim, name: &str) {
    match icon_id(name) {
        Some(id) => p.icon = id.into(),
        None => p.text = icon_fallback(name),
    }
}

fn toggle_color(icon: &str) -> WidgetColor {
    match icon {
        "bulb" | "light" | "lights" | "lamp" | "sun" | "brightness" => WidgetColor::Amber,
        "power" | "fan" => WidgetColor::Emerald,
        "heart" => WidgetColor::Rose,
        _ => WidgetColor::Accent,
    }
}

/// Intrinsic (preferred) size of a node.
fn measure(node: &WidgetNode) -> (f32, f32) {
    match node {
        WidgetNode::Column { gap, children } => {
            let gaps = *gap as f32 * children.len().saturating_sub(1) as f32;
            children.iter().map(measure).fold((0.0_f32, gaps), |(w, h), (cw, ch)| {
                (w.max(cw), h + ch)
            })
        }
        WidgetNode::Row { gap, children, .. } => {
            let gaps = *gap as f32 * children.len().saturating_sub(1) as f32;
            children.iter().map(measure).fold((gaps, 0.0_f32), |(w, h), (cw, ch)| {
                (w + cw, h.max(ch))
            })
        }
        WidgetNode::Text { value, style, .. } => (text_width(value, *style), line_height(*style)),
        WidgetNode::Icon { .. } => (ICON_SIZE, ICON_SIZE),
        WidgetNode::Progress { .. } => (PROGRESS_MIN_W, PROGRESS_H),
        WidgetNode::Toggle { .. } => (TOGGLE_W, TOGGLE_H),
        WidgetNode::Button { label, icon, .. } => {
            let has_icon = icon.as_deref().is_some_and(|i| !i.is_empty());
            let w = match (has_icon, label.is_empty()) {
                (true, true) => BUTTON_H,
                (true, false) => {
                    text_width(label, WidgetTextStyle::Body) + 2.0 * BUTTON_PAD_X + BUTTON_ICON + 6.0
                }
                (false, _) => text_width(label, WidgetTextStyle::Body) + 2.0 * BUTTON_PAD_X,
            };
            (w, BUTTON_H)
        }
        WidgetNode::Artwork { size } => (*size as f32, *size as f32),
        WidgetNode::Spacer => (0.0, 0.0),
    }
}

/// Leaves that keep their intrinsic width instead of stretching across a column.
fn keeps_intrinsic_width(node: &WidgetNode) -> bool {
    matches!(
        node,
        WidgetNode::Icon { .. }
            | WidgetNode::Toggle { .. }
            | WidgetNode::Button { .. }
            | WidgetNode::Artwork { .. }
    )
}

/// Row children that absorb free horizontal space: spacers, progress bars, and columns
/// that hold a progress bar (so a bar inside a text column spans the card, not the title).
fn grows_in_row(node: &WidgetNode) -> bool {
    match node {
        WidgetNode::Spacer | WidgetNode::Progress { .. } => true,
        WidgetNode::Column { children, .. } => {
            children.iter().any(|c| matches!(c, WidgetNode::Progress { .. }))
        }
        _ => false,
    }
}

fn shrinks_in_row(node: &WidgetNode) -> bool {
    matches!(
        node,
        WidgetNode::Text { .. } | WidgetNode::Column { .. } | WidgetNode::Row { .. }
    )
}

/// Lays out `tree` into a `width` x `height` content box.
pub fn layout(tree: &WidgetNode, width: f32, height: f32) -> Vec<Prim> {
    let mut out = Vec::new();
    place(tree, 0.0, 0.0, width, height, true, &mut out);
    // Drop anything that ended up entirely outside the content box.
    out.retain(|p| p.x < width && p.y < height && p.x + p.w > 0.0 && p.y + p.h > 0.0);
    out
}

fn place(node: &WidgetNode, x: f32, y: f32, w: f32, h: f32, root: bool, out: &mut Vec<Prim>) {
    match node {
        WidgetNode::Column { gap, children } => {
            place_column(*gap as f32, children, x, y, w, h, root, out)
        }
        WidgetNode::Row {
            gap,
            space_between,
            children,
        } => place_row(*gap as f32, *space_between, children, x, y, w, h, out),
        WidgetNode::Text { value, style, color } => {
            let mut p = Prim::new(PrimKind::Text, x, y, w, h);
            p.text = value.clone();
            p.style = *style;
            p.color = *color;
            out.push(p);
        }
        WidgetNode::Icon { name, color } => {
            let mut p = Prim::new(PrimKind::Icon, x, y, w, h);
            set_icon(&mut p, name);
            p.color = *color;
            p.style = WidgetTextStyle::Title;
            out.push(p);
        }
        WidgetNode::Progress { value, color } => {
            let mut p = Prim::new(PrimKind::Progress, x, y, w, h);
            p.value = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
            p.color = *color;
            out.push(p);
        }
        WidgetNode::Toggle {
            icon,
            active,
            action,
        } => {
            let mut p = Prim::new(PrimKind::Toggle, x, y, w, h);
            set_icon(&mut p, icon);
            p.color = toggle_color(icon);
            p.style = WidgetTextStyle::Caption;
            p.active = *active;
            p.action = action.clone();
            out.push(p);
        }
        WidgetNode::Button {
            label,
            icon,
            action,
        } => {
            let mut p = Prim::new(PrimKind::Button, x, y, w, h);
            p.text = label.clone();
            if let Some(name) = icon.as_deref().filter(|n| !n.is_empty()) {
                match icon_id(name) {
                    Some(id) => p.icon = id.into(),
                    // Unknown icon on an icon-only button: show its letter as the label.
                    None if label.is_empty() => p.text = icon_fallback(name),
                    None => {}
                }
            }
            p.style = WidgetTextStyle::Body;
            p.action = action.clone();
            out.push(p);
        }
        WidgetNode::Artwork { .. } => {
            // Always square: shrink to whichever side the parent constrained.
            let side = w.min(h);
            out.push(Prim::new(PrimKind::Artwork, x, y, side, side));
        }
        WidgetNode::Spacer => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn place_column(
    gap: f32,
    children: &[WidgetNode],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    root: bool,
    out: &mut Vec<Prim>,
) {
    if children.is_empty() {
        return;
    }
    let sizes: Vec<(f32, f32)> = children.iter().map(measure).collect();
    let spacers = children.iter().filter(|c| matches!(c, WidgetNode::Spacer)).count();
    let fixed: f32 = sizes.iter().map(|s| s.1).sum::<f32>() + gap * (children.len() - 1) as f32;
    let leftover = h - fixed;
    let spacer_h = if spacers > 0 { leftover.max(0.0) / spacers as f32 } else { 0.0 };

    // The top-level column is vertically centred in the card (WidgetKit style);
    // nested columns stack from the top of whatever box their parent gave them.
    let mut cy = y + if root && spacers == 0 && leftover > 0.0 { leftover / 2.0 } else { 0.0 };

    for (child, (mw, mh)) in children.iter().zip(sizes) {
        let ch = if matches!(child, WidgetNode::Spacer) { spacer_h } else { mh };
        let cw = if keeps_intrinsic_width(child) { mw.min(w) } else { w };
        place(child, x, cy, cw, ch, false, out);
        cy += ch + gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn place_row(
    gap: f32,
    space_between: bool,
    children: &[WidgetNode],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    out: &mut Vec<Prim>,
) {
    if children.is_empty() {
        return;
    }
    let n = children.len();
    let sizes: Vec<(f32, f32)> = children.iter().map(measure).collect();
    let mut widths: Vec<f32> = sizes.iter().map(|s| s.0).collect();
    let leftover = w - widths.iter().sum::<f32>() - gap * (n - 1) as f32;
    let growers = children.iter().filter(|c| grows_in_row(c)).count();
    let mut extra_gap = 0.0;

    if leftover < 0.0 {
        // Shrink text / containers proportionally; their text primitives elide.
        let shrinkable: f32 = children
            .iter()
            .zip(&widths)
            .filter(|(c, _)| shrinks_in_row(c))
            .map(|(_, w)| *w)
            .sum();
        if shrinkable > 0.0 {
            let deficit = -leftover;
            for (child, cw) in children.iter().zip(widths.iter_mut()) {
                if shrinks_in_row(child) {
                    *cw = (*cw - deficit * (*cw / shrinkable)).max(0.0);
                }
            }
        }
    } else if growers > 0 {
        let share = leftover / growers as f32;
        for (child, cw) in children.iter().zip(widths.iter_mut()) {
            if grows_in_row(child) {
                *cw += share;
            }
        }
    } else if space_between && n > 1 {
        extra_gap = leftover / (n - 1) as f32;
    }

    let mut cx = x;
    for ((child, (_, mh)), cw) in children.iter().zip(sizes).zip(widths) {
        let ch = mh.min(h);
        let cy = y + (h - ch) / 2.0;
        place(child, cx, cy, cw, ch, false, out);
        cx += cw + gap + extra_gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str, style: WidgetTextStyle) -> WidgetNode {
        WidgetNode::Text {
            value: value.into(),
            style,
            color: WidgetColor::Primary,
        }
    }

    /// Same shape as packages/apps/home-assistant/widgets/lights.mjs.
    fn lights_tree() -> WidgetNode {
        WidgetNode::Row {
            gap: 0,
            space_between: true,
            children: vec![
                WidgetNode::Column {
                    gap: 4,
                    children: vec![
                        text("HOME ASSISTANT", WidgetTextStyle::Caption),
                        text("Living Room", WidgetTextStyle::Title),
                        text("Lights On · 80%", WidgetTextStyle::Body),
                    ],
                },
                WidgetNode::Toggle {
                    icon: "bulb".into(),
                    active: true,
                    action: "toggle_lights".into(),
                },
            ],
        }
    }

    #[test]
    fn space_between_row_pins_toggle_to_trailing_edge() {
        let prims = layout(&lights_tree(), 336.0, 106.0);
        assert_eq!(prims.len(), 4);
        let toggle = prims.iter().find(|p| p.kind == PrimKind::Toggle).unwrap();
        assert_eq!(toggle.x + toggle.w, 336.0);
        assert_eq!(toggle.action, "toggle_lights");
        assert_eq!(toggle.color, WidgetColor::Amber);
        assert!((toggle.y + toggle.h / 2.0 - 53.0).abs() < 0.01, "vertically centred");

        let texts: Vec<_> = prims.iter().filter(|p| p.kind == PrimKind::Text).collect();
        assert_eq!(texts[0].x, 0.0);
        assert!(texts[0].y < texts[1].y && texts[1].y < texts[2].y);
        assert!(texts.iter().all(|t| t.x + t.w <= toggle.x));
    }

    #[test]
    fn overflowing_row_shrinks_text_not_controls() {
        let tree = WidgetNode::Row {
            gap: 8,
            space_between: false,
            children: vec![
                text("An extremely long widget headline that cannot fit", WidgetTextStyle::Title),
                WidgetNode::Toggle {
                    icon: "power".into(),
                    active: false,
                    action: "power".into(),
                },
            ],
        };
        let prims = layout(&tree, 208.0, 106.0);
        let t = &prims[0];
        let toggle = &prims[1];
        assert_eq!(toggle.w, TOGGLE_W);
        assert!((t.w + 8.0 + toggle.w - 208.0).abs() < 0.01);
    }

    #[test]
    fn progress_and_spacers_absorb_free_space() {
        let tree = WidgetNode::Column {
            gap: 0,
            children: vec![
                text("Top", WidgetTextStyle::Body),
                WidgetNode::Spacer,
                WidgetNode::Row {
                    gap: 10,
                    space_between: false,
                    children: vec![
                        WidgetNode::Icon {
                            name: "music".into(),
                            color: WidgetColor::Accent,
                        },
                        WidgetNode::Progress {
                            value: 1.7,
                            color: WidgetColor::Accent,
                        },
                    ],
                },
            ],
        };
        let prims = layout(&tree, 300.0, 100.0);
        let icon = prims.iter().find(|p| p.kind == PrimKind::Icon).unwrap();
        let bar = prims.iter().find(|p| p.kind == PrimKind::Progress).unwrap();
        assert_eq!(icon.icon, "music");
        assert!(icon.text.is_empty());
        assert_eq!(icon.y + icon.h, 100.0, "spacer pushes last row to the bottom");
        assert_eq!(bar.x, ICON_SIZE + 10.0);
        assert_eq!(bar.x + bar.w, 300.0);
        assert_eq!(bar.value, 1.0, "progress value is clamped");
    }

    #[test]
    fn icon_names_and_aliases_resolve_to_bundled_ids() {
        assert_eq!(icon_id("bulb"), Some("bulb"));
        assert_eq!(icon_id("Light"), Some("bulb"));
        assert_eq!(icon_id("weather"), Some("cloud-sun"));
        assert_eq!(icon_id("volume-mute"), Some("volume-off"));
        assert_eq!(icon_id("garage"), None);
        for id in ICON_IDS {
            assert_eq!(icon_id(id), Some(id), "{id} must resolve to itself");
        }
    }

    #[test]
    fn every_icon_id_has_an_svg() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/icons");
        for id in ICON_IDS {
            assert!(dir.join(format!("{id}.svg")).is_file(), "missing ui/icons/{id}.svg");
        }
        let svgs = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(svgs, ICON_IDS.len(), "ui/icons has SVGs not listed in ICON_IDS");
    }

    #[test]
    fn every_icon_id_is_wired_in_slint() {
        let slint = include_str!("../ui/common.slint");
        for id in ICON_IDS {
            assert!(
                slint.contains(&format!("@image-url(\"icons/{id}.svg\")")),
                "SbIcon in common.slint does not map {id}"
            );
        }
    }

    #[test]
    fn unknown_icons_fall_back_to_initial() {
        let tree = WidgetNode::Toggle {
            icon: "garage".into(),
            active: false,
            action: "open".into(),
        };
        let prims = layout(&tree, 100.0, 40.0);
        assert_eq!(prims[0].icon, "");
        assert_eq!(prims[0].text, "G");
        assert_eq!(icon_fallback("  "), "?");
    }

    #[test]
    fn column_with_progress_fills_row() {
        let tree = WidgetNode::Row {
            gap: 10,
            space_between: false,
            children: vec![
                WidgetNode::Artwork { size: 60 },
                WidgetNode::Column {
                    gap: 4,
                    children: vec![
                        text("Short", WidgetTextStyle::Title),
                        WidgetNode::Progress {
                            value: 0.5,
                            color: WidgetColor::Primary,
                        },
                    ],
                },
            ],
        };
        let prims = layout(&tree, 300.0, 80.0);
        let bar = prims.iter().find(|p| p.kind == PrimKind::Progress).unwrap();
        assert_eq!(bar.x, 70.0);
        assert_eq!(bar.x + bar.w, 300.0, "progress spans to the row's end");
    }

    #[test]
    fn icon_only_button_is_square() {
        let tree = WidgetNode::Row {
            gap: 0,
            space_between: false,
            children: vec![WidgetNode::Button {
                label: String::new(),
                icon: Some("next".into()),
                action: "media.next".into(),
            }],
        };
        let prims = layout(&tree, 200.0, 40.0);
        assert_eq!(prims[0].w, BUTTON_H);
        assert_eq!(prims[0].icon, "next");
        assert!(prims[0].text.is_empty());
    }
}
