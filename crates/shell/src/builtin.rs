//! First-party widgets rendered natively by the shell. They emit the same `WidgetNode`
//! trees as installed QuickJS widgets so both go through one renderer and one Edit Mode.

use serde::{Deserialize, Serialize};
use superbird_protocol::{MediaState, WeatherState, WidgetColor, WidgetNode, WidgetSize, WidgetTextStyle};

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
    /// Live weather from superbirdd; `None` until configured / fetched.
    pub weather: Option<&'a WeatherState>,
    /// Why there is no weather (shown on the card), e.g. "Set a city in the Weather app".
    pub weather_note: Option<&'a str>,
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
            Self::Weather => weather(ctx, size),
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

fn icon_button(icon: &str, action: &str) -> WidgetNode {
    WidgetNode::Button {
        label: String::new(),
        icon: Some(icon.into()),
        action: action.into(),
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

fn weather(ctx: &BuiltinContext<'_>, size: WidgetSize) -> WidgetNode {
    use WidgetColor::*;
    use WidgetTextStyle::*;
    let Some(w) = ctx.weather else {
        // No fake numbers: say what is missing.
        let note = ctx.weather_note.unwrap_or("Weather unavailable");
        return row(
            12,
            true,
            vec![
                column(4, vec![text("—°", Display, Muted), text(note, Body, Muted)]),
                WidgetNode::Icon {
                    name: "cloud-sun".into(),
                    color: Muted,
                },
            ],
        );
    };
    let temp = text(format!("{}°", w.temp), Display, Primary);
    let info = if size == WidgetSize::Small2x1 {
        vec![temp, text(w.condition.clone(), Body, Muted)]
    } else {
        // Prototype layout: city caption, big temperature, condition with high/low.
        vec![
            text(w.city.to_uppercase(), Caption, Muted),
            temp,
            text(format!("{} · H:{}° L:{}°", w.condition, w.high, w.low), Body, Muted),
        ]
    };
    row(
        12,
        true,
        vec![
            column(4, info),
            WidgetNode::Icon {
                name: w.icon.clone(),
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
    let progress = WidgetNode::Progress {
        value: if media.duration_ms > 0 {
            (media.position_ms as f32 / media.duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        },
        color: Primary,
    };
    let play = icon_button(if media.is_playing { "pause" } else { "play" }, "media.toggle_play");
    let subtitle = if media.album.is_empty() {
        media.artist.clone()
    } else {
        format!("{} · {}", media.artist, media.album)
    };

    if size == WidgetSize::Large3x2 {
        return column(
            10,
            vec![
                row(
                    14,
                    false,
                    vec![
                        WidgetNode::Artwork { size: 96 },
                        column(
                            4,
                            vec![
                                text("NOW PLAYING", Caption, Muted),
                                text(media.track_title.clone(), Title, Primary),
                                text(subtitle, Body, Muted),
                            ],
                        ),
                    ],
                ),
                WidgetNode::Spacer,
                progress,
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
                        icon_button("prev", "media.prev"),
                        play,
                        icon_button("next", "media.next"),
                        WidgetNode::Spacer,
                    ],
                ),
            ],
        );
    }

    // 3x1 / 4x1 / 6x1: album art beside title, artist, transport controls and progress
    // (the prototype's media card).
    row(
        14,
        false,
        vec![
            WidgetNode::Artwork { size: 84 },
            column(
                6,
                vec![
                    text(media.track_title.clone(), Title, Primary),
                    text(subtitle, Body, Muted),
                    row(
                        8,
                        false,
                        vec![icon_button("prev", "media.prev"), play, icon_button("next", "media.next")],
                    ),
                    progress,
                ],
            ),
        ],
    )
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
            artwork_file: None,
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
            weather: None,
            weather_note: None,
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
    fn compact_now_playing_has_art_transport_and_progress() {
        use crate::tree_layout::PrimKind;
        let m = media();
        let ctx = BuiltinContext {
            time: "",
            date: "",
            media: &m,
            weather: None,
            weather_note: None,
        };
        for size in [WidgetSize::Medium3x1, WidgetSize::Wide4x1, WidgetSize::Banner6x1] {
            let (w, h) = crate::grid::content_px(size);
            let prims = crate::tree_layout::layout(&BuiltinKind::NowPlaying.render(&ctx, size), w, h);
            let art = prims.iter().find(|p| p.kind == PrimKind::Artwork).expect("artwork");
            assert_eq!(art.w, art.h, "{size:?} artwork is square");
            let actions: Vec<_> = prims.iter().filter(|p| !p.action.is_empty()).map(|p| p.action.as_str()).collect();
            assert_eq!(actions, ["media.prev", "media.toggle_play", "media.next"], "{size:?}");
            assert!(prims.iter().any(|p| p.kind == PrimKind::Progress), "{size:?} progress");
            let play = prims.iter().find(|p| p.action == "media.toggle_play").unwrap();
            assert_eq!(play.icon, "pause", "playing shows the pause icon");
        }
    }

    #[test]
    fn now_playing_exposes_media_actions() {
        let tree = BuiltinKind::NowPlaying.render(
            &BuiltinContext {
                time: "",
                date: "",
                media: &media(),
                weather: None,
                weather_note: None,
            },
            WidgetSize::Large3x2,
        );
        let prims = crate::tree_layout::layout(&tree, 336.0, 258.0);
        let actions: Vec<_> = prims.iter().filter(|p| !p.action.is_empty()).map(|p| p.action.as_str()).collect();
        assert_eq!(actions, ["media.prev", "media.toggle_play", "media.next"]);
    }
}
