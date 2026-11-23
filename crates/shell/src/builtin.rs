//! First-party widgets rendered natively by the shell. They emit the same `WidgetNode`
//! trees as installed QuickJS widgets so both go through one renderer and one Edit Mode.

use serde::{Deserialize, Serialize};
use superbird_protocol::{MediaState, WidgetColor, WidgetNode, WidgetSize, WidgetTextStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinKind {
    Clock,
    Weather,
    NowPlaying,
}

/// Live inputs for built-in widgets.
pub struct BuiltinContext<'a> {
    pub time: &'a str,
    pub date: &'a str,
    pub media: &'a MediaState,
}

impl BuiltinKind {
    pub const ALL: [BuiltinKind; 3] = [Self::Clock, Self::Weather, Self::NowPlaying];

    pub fn title(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Weather => "Weather",
            Self::NowPlaying => "Now Playing",
        }
    }

    pub fn sizes(self) -> Vec<WidgetSize> {
        use WidgetSize::*;
        match self {
            Self::Clock => vec![Small2x1, Medium3x1, Wide4x1],
            Self::Weather => vec![Small2x1, Medium3x1, Wide4x1],
            Self::NowPlaying => vec![Medium3x1, Wide4x1, Banner6x1, Large3x2],
        }
    }

    /// Action fired when the widget is clicked with the dial outside Edit Mode.
    pub fn primary_action(self) -> Option<&'static str> {
        match self {
            Self::NowPlaying => Some("media.toggle_play"),
            _ => None,
        }
    }

    pub fn render(self, ctx: &BuiltinContext<'_>, size: WidgetSize) -> WidgetNode {
        match self {
            Self::Clock => clock(ctx, size),
            Self::Weather => weather(size),
            Self::NowPlaying => now_playing(ctx.media, size),
        }
    }
}

fn text(value: impl Into<String>, style: WidgetTextStyle, color: WidgetColor) -> WidgetNode {
    WidgetNode::Text {
        value: value.into(),
        style,
        color,
    }
}

fn column(gap: u16, children: Vec<WidgetNode>) -> WidgetNode {
    WidgetNode::Column { gap, children }
}

fn row(gap: u16, space_between: bool, children: Vec<WidgetNode>) -> WidgetNode {
    WidgetNode::Row {
        gap,
        space_between,
        children,
    }
}

fn clock(ctx: &BuiltinContext<'_>, size: WidgetSize) -> WidgetNode {
    use WidgetColor::*;
    use WidgetTextStyle::*;
    let face = column(
        4,
        vec![text(ctx.time, Display, Primary), text(ctx.date, Body, Muted)],
    );
    match size {
        WidgetSize::Small2x1 | WidgetSize::Medium3x1 => face,
        _ => row(
            12,
            true,
            vec![
                face,
                WidgetNode::Icon {
                    name: "clock".into(),
                    color: Muted,
                },
            ],
        ),
    }
}

fn weather(size: WidgetSize) -> WidgetNode {
    use WidgetColor::*;
    use WidgetTextStyle::*;
    let detail = if size == WidgetSize::Small2x1 {
        "Partly Cloudy"
    } else {
        "Partly Cloudy · West Palm Beach"
    };
    let mut info = vec![text("72°", Display, Primary), text(detail, Body, Muted)];
    if size == WidgetSize::Wide4x1 {
        info.push(text("H 78°  ·  L 66°", Caption, Amber));
    }
    row(
        12,
        true,
        vec![
            column(4, info),
            WidgetNode::Icon {
                name: "cloud-sun".into(),
                color: Amber,
            },
        ],
    )
}

fn fmt_ms(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn now_playing(media: &MediaState, size: WidgetSize) -> WidgetNode {
    use WidgetColor::*;
    use WidgetTextStyle::*;
    let progress = if media.duration_ms > 0 {
        (media.position_ms as f32 / media.duration_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let play = WidgetNode::Toggle {
        icon: if media.is_playing { "pause" } else { "play" }.into(),
        active: media.is_playing,
        action: "media.toggle_play".into(),
    };
    let subtitle = if media.album.is_empty() {
        media.artist.clone()
    } else {
        format!("{} · {}", media.artist, media.album)
    };

    if size == WidgetSize::Large3x2 {
        return column(
            8,
            vec![
                row(
                    0,
                    true,
                    vec![
                        text("NOW PLAYING", Caption, Muted),
                        WidgetNode::Icon {
                            name: "music".into(),
                            color: Accent,
                        },
                    ],
                ),
                WidgetNode::Spacer,
                text(media.track_title.clone(), Title, Primary),
                text(subtitle, Body, Muted),
                WidgetNode::Progress {
                    value: progress,
                    color: Accent,
                },
                row(
                    0,
                    true,
                    vec![
                        text(fmt_ms(media.position_ms), Caption, Muted),
                        text(fmt_ms(media.duration_ms), Caption, Muted),
                    ],
                ),
                row(
                    16,
                    false,
                    vec![
                        WidgetNode::Spacer,
                        WidgetNode::Button {
                            label: "◀◀".into(),
                            action: "media.prev".into(),
                        },
                        play,
                        WidgetNode::Button {
                            label: "▶▶".into(),
                            action: "media.next".into(),
                        },
                        WidgetNode::Spacer,
                    ],
                ),
            ],
        );
    }

    let status = if media.is_playing { "▶ Playing via Spotify Bridge" } else { "❚❚ Paused" };
    let mut info = vec![
        text("NOW PLAYING", Caption, Muted),
        text(media.track_title.clone(), Title, Primary),
        text(subtitle, Body, Muted),
    ];
    if size == WidgetSize::Medium3x1 {
        info.push(text(status, Caption, Accent));
    } else {
        info.push(WidgetNode::Progress {
            value: progress,
            color: Accent,
        });
    }
    let mut children = vec![column(4, info)];
    if size == WidgetSize::Banner6x1 {
        children.push(WidgetNode::Button {
            label: "◀◀".into(),
            action: "media.prev".into(),
        });
        children.push(play);
        children.push(WidgetNode::Button {
            label: "▶▶".into(),
            action: "media.next".into(),
        });
    } else {
        children.push(play);
    }
    row(16, false, children)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media() -> MediaState {
        MediaState {
            track_title: "Midnight Horizon".into(),
            artist: "Tycho".into(),
            album: "Epoch".into(),
            artwork_path: None,
            is_playing: true,
            position_ms: 94_000,
            duration_ms: 248_000,
            volume_pct: 68,
        }
    }

    #[test]
    fn every_builtin_renders_every_declared_size() {
        let m = media();
        let ctx = BuiltinContext {
            time: "10:42",
            date: "Sun, Nov 22",
            media: &m,
        };
        for kind in BuiltinKind::ALL {
            for size in kind.sizes() {
                let tree = kind.render(&ctx, size);
                let (w, h) = crate::grid::content_px(size);
                let prims = crate::tree_layout::layout(&tree, w, h);
                assert!(!prims.is_empty(), "{kind:?} {size:?} rendered nothing");
                for p in &prims {
                    assert!(p.y + p.h <= h + 0.5, "{kind:?} {size:?} overflows: {p:?}");
                }
            }
        }
    }

    #[test]
    fn now_playing_exposes_media_actions() {
        let tree = BuiltinKind::NowPlaying.render(
            &BuiltinContext {
                time: "",
                date: "",
                media: &media(),
            },
            WidgetSize::Large3x2,
        );
        let prims = crate::tree_layout::layout(&tree, 336.0, 258.0);
        let actions: Vec<_> = prims.iter().filter(|p| !p.action.is_empty()).map(|p| p.action.as_str()).collect();
        assert_eq!(actions, ["media.prev", "media.toggle_play", "media.next"]);
    }
}
