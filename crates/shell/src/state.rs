//! Homescreen widget layout, Edit Mode operations (add, move, resize, remove),
//! QuickJS snapshot binding, and JSON persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use superbird_protocol::{
    AgendaItem, AppManifest, BluetoothState, MediaState, NetworkLink, OnboardingState, SpotifyDeviceInfo, SpotifyLinkState, VoicePhase, VoiceState,
    WeatherState, WidgetColor, WidgetDecl, WidgetNode, WidgetSize, WidgetSnapshot,
    WidgetTextStyle,
};
use uuid::Uuid;

use crate::builtin::{BuiltinContext, BuiltinKind};
use crate::grid::{self, Rect};

/// Known dev-mode Home Assistant app UUID matching `packages/apps/home-assistant/manifest.json`.
pub const DEFAULT_HA_APP_ID: Uuid = Uuid::from_u128(0x019a4f12_8b3c_7000_8000_000000000001);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WidgetSource {
    Builtin {
        builtin: BuiltinKind,
    },
    QuickJs {
        app_id: Uuid,
        widget_id: String,
    },
}

pub const NUM_PAGES: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedWidget {
    pub instance_id: String,
    pub source: WidgetSource,
    #[serde(default)]
    pub page: u8,
    pub col: u8,
    pub row: u8,
    pub size: WidgetSize,
}

impl PlacedWidget {
    pub fn rect(&self) -> Rect {
        Rect::new(self.col, self.row, self.size)
    }

    pub fn is_quickjs(&self) -> bool {
        matches!(self.source, WidgetSource::QuickJs { .. })
    }
}

/// Entry shown in the Edit Mode "Add Widget" catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub catalog_id: String,
    pub app_name: String,
    pub title: String,
    pub source: WidgetSource,
    pub sizes: Vec<WidgetSize>,
    pub default_size: WidgetSize,
    pub is_quickjs: bool,
    pub fits: bool,
}

/// Candidate cell on the 6x2 grid shown while moving a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveSlot {
    pub col: u8,
    pub row: u8,
    pub cols: u8,
    pub rows: u8,
    pub is_current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedLayout {
    widgets: Vec<PlacedWidget>,
    /// Chosen wallpaper (`wallpaper::Wallpaper::key`); absent in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wallpaper: Option<String>,
}

pub struct HomescreenState {
    pub widgets: Vec<PlacedWidget>,
    /// Latest `WidgetNode` tree received from `superbirdd` per `instance_id`.
    pub snapshots: HashMap<String, WidgetNode>,
    /// Installed `.ctapp` manifests reported by `superbirdd`.
    pub apps: Vec<AppManifest>,
    pub media: MediaState,
    pub brightness_pct: u8,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    /// Per cgroup slice (0 when the daemon cannot read them, e.g. host dev).
    pub ram_daemon_mb: u32,
    pub ram_shell_mb: u32,
    pub ram_app_mb: u32,
    pub active_slot: String,
    /// How the device reaches the network (top bar).
    pub network: NetworkLink,
    /// False while the daemon reports the backlight off.
    pub display_on: bool,
    /// Live weather / today's next agenda item from superbirdd.
    pub weather: Option<WeatherState>,
    pub weather_note: Option<String>,
    pub next_event: Option<AgendaItem>,
    /// Coming week for the Calendar screen, and why it may be empty.
    pub upcoming: Vec<AgendaItem>,
    pub agenda_note: Option<String>,
    /// Spotify Web API link (Settings, Now Playing devices).
    pub spotify: SpotifyLinkState,
    pub spotify_devices: Vec<SpotifyDeviceInfo>,
    /// Bluetooth radio and nearby devices (Settings → Bluetooth).
    pub bluetooth: BluetoothState,
    /// When `media` was last reported (to advance the progress bar between reports).
    pub media_at: Option<std::time::Instant>,
    pub os_version: String,
    /// Open native app screen (`crate::apps`).
    pub nav: crate::apps::Nav,
    /// Persisted wallpaper choice (`wallpaper::Wallpaper::key`).
    pub wallpaper: Option<String>,
    /// First-boot phone setup, as reported by superbirdd (`None` until connected).
    pub onboarding: Option<OnboardingState>,
    /// Voice assistant session state from superbirdd.
    pub voice: VoiceState,
    pub bluetooth_connected: bool,
    /// App running in (or frozen in) `app-runtime.slice`, for the dock indicator.
    pub active_app_id: Option<Uuid>,
    pub app_frozen: bool,
    pub edit_mode: bool,
    pub moving_instance_id: Option<String>,
    pub picker_open: bool,
    pub active_page: u8,
    pub focused_widget_idx: usize,
    pub state_path: Option<PathBuf>,
    next_instance_seq: u64,
}

impl HomescreenState {
    pub fn new(state_path: Option<PathBuf>) -> Self {
        let persisted = state_path.as_deref().and_then(load_persisted);
        let wallpaper = persisted.as_ref().and_then(|p| p.wallpaper.clone());
        let widgets = persisted
            .map(|p| p.widgets)
            .filter(|w| !w.is_empty())
            .unwrap_or_else(default_layout);

        let mut st = Self {
            widgets,
            snapshots: HashMap::new(),
            apps: Vec::new(),
            media: MediaState {
                track_title: "Midnight Horizon".into(),
                artist: "Tycho".into(),
                album: "Epoch".into(),
                artwork_path: None,
                artwork_file: None,
                is_playing: true,
                position_ms: 94_000,
                duration_ms: 248_000,
                volume_pct: 68,
            },
            brightness_pct: 90,
            ram_used_mb: 118,
            ram_total_mb: 512,
            ram_daemon_mb: 0,
            ram_shell_mb: 0,
            ram_app_mb: 0,
            active_slot: "A".into(),
            network: NetworkLink::Offline,
            display_on: true,
            weather: None,
            weather_note: Some("Connecting to ThingOS…".into()),
            next_event: None,
            upcoming: Vec::new(),
            agenda_note: None,
            spotify: SpotifyLinkState::default(),
            spotify_devices: Vec::new(),
            bluetooth: BluetoothState::default(),
            media_at: None,
            os_version: String::new(),
            nav: crate::apps::Nav::default(),
            wallpaper,
            onboarding: None,
            voice: VoiceState {
                phase: VoicePhase::Idle,
                level: 0.0,
                message: None,
            },
            bluetooth_connected: false,
            active_app_id: None,
            app_frozen: false,
            edit_mode: false,
            moving_instance_id: None,
            picker_open: false,
            active_page: 0,
            focused_widget_idx: 0,
            state_path,
            next_instance_seq: 1,
        };
        // Seed a helpful initial snapshot for the default Home Assistant widget so
        // standalone preview (without superbirdd) renders a realistic card until live data arrives.
        st.snapshots.insert("w-home".into(), default_ha_placeholder());
        st
    }

    pub fn save(&self) {
        let Some(path) = &self.state_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let payload = PersistedLayout {
            widgets: self.widgets.clone(),
            wallpaper: self.wallpaper.clone(),
        };
        if let Ok(raw) = serde_json::to_string_pretty(&payload) {
            let _ = fs::write(path, raw);
        }
    }

    pub fn find_decl(&self, app_id: Uuid, widget_id: &str) -> Option<(&AppManifest, &WidgetDecl)> {
        self.apps.iter().find_map(|app| {
            if app.id != app_id && !app_id.is_nil() {
                return None;
            }
            app.widgets
                .iter()
                .find(|w| w.id == widget_id)
                .map(|decl| (app, decl))
        })
    }

    pub fn widget_title(&self, w: &PlacedWidget) -> String {
        match &w.source {
            WidgetSource::Builtin { builtin } => builtin.title().into(),
            WidgetSource::QuickJs { app_id, widget_id } => self
                .find_decl(*app_id, widget_id)
                .map(|(_, decl)| decl.title.clone())
                .unwrap_or_else(|| widget_id.clone()),
        }
    }

    pub fn supported_sizes(&self, w: &PlacedWidget) -> Vec<WidgetSize> {
        match &w.source {
            WidgetSource::Builtin { builtin } => builtin.sizes(),
            WidgetSource::QuickJs { app_id, widget_id } => self
                .find_decl(*app_id, widget_id)
                .map(|(_, decl)| decl.sizes.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    vec![
                        WidgetSize::Small2x1,
                        WidgetSize::Medium3x1,
                        WidgetSize::Wide4x1,
                        WidgetSize::Large3x2,
                    ]
                }),
        }
    }

    /// Returns the `WidgetNode` tree to render for a placed widget.
    pub fn render_tree(&self, w: &PlacedWidget, time: &str, date: &str) -> WidgetNode {
        match &w.source {
            WidgetSource::Builtin { builtin } => {
                let ctx = BuiltinContext {
                    time,
                    date,
                    media: &self.media,
                    weather: self.weather.as_ref(),
                    weather_note: self.weather_note.as_deref(),
                };
                builtin.render(&ctx, w.size)
            }
            WidgetSource::QuickJs { widget_id, .. } => self
                .snapshots
                .get(&w.instance_id)
                .cloned()
                .unwrap_or_else(|| loading_placeholder(&self.widget_title(w), widget_id)),
        }
    }

    /// Widgets placed on the currently visible homescreen page.
    pub fn page_widgets(&self) -> Vec<&PlacedWidget> {
        self.widgets
            .iter()
            .filter(|w| w.page == self.active_page)
            .collect()
    }

    pub fn set_page(&mut self, page: u8) {
        self.active_page = page % NUM_PAGES;
        self.moving_instance_id = None;
        let count = self.page_widgets().len();
        self.focused_widget_idx = if count > 0 {
            self.focused_widget_idx.min(count - 1)
        } else {
            0
        };
    }

    /// Occupied rects on the same page, excluding a specific widget (for move / resize checks).
    fn occupied_except(&self, exclude_id: &str) -> Vec<Rect> {
        let page = self
            .widgets
            .iter()
            .find(|w| w.instance_id == exclude_id)
            .map(|w| w.page)
            .unwrap_or(self.active_page);
        self.widgets
            .iter()
            .filter(|w| w.page == page && w.instance_id != exclude_id)
            .map(PlacedWidget::rect)
            .collect()
    }

    fn all_occupied(&self) -> Vec<Rect> {
        self.widgets
            .iter()
            .filter(|w| w.page == self.active_page)
            .map(PlacedWidget::rect)
            .collect()
    }

    /// Applies an incoming QuickJS widget snapshot from `superbirdd`.
    pub fn apply_snapshot(&mut self, snapshot: WidgetSnapshot) {
        self.snapshots
            .insert(snapshot.instance_id.clone(), snapshot.tree);
        // Keep placed widget size in sync if daemon updated it for an existing instance.
        if let Some(idx) = self
            .widgets
            .iter()
            .position(|w| w.instance_id == snapshot.instance_id)
        {
            if self.widgets[idx].size != snapshot.size {
                let (col, row) = (self.widgets[idx].col, self.widgets[idx].row);
                let occupied = self.occupied_except(&snapshot.instance_id);
                if grid::fits(&Rect::new(col, row, snapshot.size), &occupied) {
                    self.widgets[idx].size = snapshot.size;
                }
            }
        }
    }

    pub fn apply_apps(&mut self, apps: Vec<AppManifest>) {
        self.apps = apps;
    }

    /// Lists all built-in and installed QuickJS widgets available to add in Edit Mode.
    pub fn catalog(&self) -> Vec<CatalogEntry> {
        let occupied = self.all_occupied();
        let mut entries = Vec::new();

        // Installed QuickJS widgets first so third-party widgets are prominent.
        for app in &self.apps {
            for decl in &app.widgets {
                let sizes = if decl.sizes.is_empty() {
                    vec![WidgetSize::Medium3x1]
                } else {
                    decl.sizes.clone()
                };
                let default_size = sizes
                    .iter()
                    .copied()
                    .find(|&s| grid::first_free(s, &occupied).is_some())
                    .unwrap_or(sizes[0]);
                let fits = grid::first_free(default_size, &occupied).is_some();
                entries.push(CatalogEntry {
                    catalog_id: format!("qjs:{}:{}", app.id, decl.id),
                    app_name: app.name.clone(),
                    title: decl.title.clone(),
                    source: WidgetSource::QuickJs {
                        app_id: app.id,
                        widget_id: decl.id.clone(),
                    },
                    sizes,
                    default_size,
                    is_quickjs: true,
                    fits,
                });
            }
        }

        // Built-in native widgets.
        for builtin in BuiltinKind::ALL {
            let sizes = builtin.sizes();
            let default_size = sizes
                .iter()
                .copied()
                .find(|&s| grid::first_free(s, &occupied).is_some())
                .unwrap_or(sizes[0]);
            let fits = grid::first_free(default_size, &occupied).is_some();
            entries.push(CatalogEntry {
                catalog_id: format!("builtin:{}", builtin.title().to_lowercase().replace(' ', "_")),
                app_name: "ThingOS".into(),
                title: builtin.title().into(),
                source: WidgetSource::Builtin { builtin },
                sizes,
                default_size,
                is_quickjs: false,
                fits,
            });
        }

        entries
    }

    /// Adds a widget from the catalog onto the first available slot on the 6x2 grid.
    pub fn add_from_catalog(&mut self, catalog_id: &str) -> Option<PlacedWidget> {
        let entry = self
            .catalog()
            .into_iter()
            .find(|e| e.catalog_id == catalog_id)?;
        let occupied = self.all_occupied();
        let size = entry
            .sizes
            .iter()
            .copied()
            .find(|&s| grid::first_free(s, &occupied).is_some())?;
        let (col, row) = grid::first_free(size, &occupied)?;

        let instance_id = self.alloc_instance_id();
        let placed = PlacedWidget {
            instance_id,
            source: entry.source,
            page: self.active_page,
            col,
            row,
            size,
        };
        self.widgets.push(placed.clone());
        self.focused_widget_idx = self.page_widgets().len().saturating_sub(1);
        self.picker_open = false;
        self.save();
        Some(placed)
    }

    fn alloc_instance_id(&mut self) -> String {
        loop {
            let id = format!("w-{}", self.next_instance_seq);
            self.next_instance_seq += 1;
            if self.widgets.iter().all(|w| w.instance_id != id) {
                return id;
            }
        }
    }

    /// Removes a placed widget by `instance_id`. Returns the removed widget if found.
    pub fn remove_widget(&mut self, instance_id: &str) -> Option<PlacedWidget> {
        let idx = self
            .widgets
            .iter()
            .position(|w| w.instance_id == instance_id)?;
        let removed = self.widgets.remove(idx);
        self.snapshots.remove(instance_id);
        if self.moving_instance_id.as_deref() == Some(instance_id) {
            self.moving_instance_id = None;
        }
        if !self.widgets.is_empty() {
            self.focused_widget_idx = self.focused_widget_idx.min(self.widgets.len() - 1);
        } else {
            self.focused_widget_idx = 0;
        }
        self.save();
        Some(removed)
    }

    /// All valid destination slots for `instance_id` during Move Mode.
    /// Includes empty slots that fit AND swaps with a single widget whose rect can fit in our old slot.
    pub fn valid_move_slots(&self, instance_id: &str) -> Vec<MoveSlot> {
        let Some(target) = self.widgets.iter().find(|w| w.instance_id == instance_id) else {
            return Vec::new();
        };
        let occupied = self.occupied_except(instance_id);
        let old_rect = target.rect();

        grid::candidate_positions(target.size)
            .into_iter()
            .filter(|&(col, row)| {
                let cand = Rect::new(col, row, target.size);
                if grid::fits(&cand, &occupied) {
                    return true;
                }
                // Also allow clean 1-to-1 swap when exactly one widget overlaps `cand`
                // and that widget fits at `old_rect.col, old_rect.row` without colliding with others.
                self.find_swappable(instance_id, cand, old_rect).is_some()
            })
            .map(|(col, row)| MoveSlot {
                col,
                row,
                cols: target.size.cols(),
                rows: target.size.rows(),
                is_current: col == target.col && row == target.row,
            })
            .collect()
    }

    fn find_swappable(&self, moving_id: &str, cand: Rect, old_rect: Rect) -> Option<usize> {
        let page = self
            .widgets
            .iter()
            .find(|w| w.instance_id == moving_id)
            .map(|w| w.page)
            .unwrap_or(self.active_page);
        let overlapping: Vec<usize> = self
            .widgets
            .iter()
            .enumerate()
            .filter(|(_, w)| w.page == page && w.instance_id != moving_id && cand.overlaps(&w.rect()))
            .map(|(i, _)| i)
            .collect();
        if overlapping.len() != 1 {
            return None;
        }
        let other_idx = overlapping[0];
        let other = &self.widgets[other_idx];
        let other_new = Rect::new(old_rect.col, old_rect.row, other.size);
        if !other_new.in_bounds() || cand.overlaps(&other_new) {
            return None;
        }
        let others: Vec<Rect> = self
            .widgets
            .iter()
            .enumerate()
            .filter(|(i, w)| w.page == page && *i != other_idx && w.instance_id != moving_id)
            .map(|(_, w)| w.rect())
            .collect();
        if grid::fits(&other_new, &others) {
            Some(other_idx)
        } else {
            None
        }
    }

    /// Moves `instance_id` to `(col, row)` if valid (either free space or a clean 1-to-1 swap).
    pub fn move_widget(&mut self, instance_id: &str, col: u8, row: u8) -> bool {
        let Some(idx) = self.widgets.iter().position(|w| w.instance_id == instance_id) else {
            return false;
        };
        let size = self.widgets[idx].size;
        let old_rect = self.widgets[idx].rect();
        let cand = Rect::new(col, row, size);
        if !cand.in_bounds() {
            return false;
        }

        let occupied = self.occupied_except(instance_id);
        if grid::fits(&cand, &occupied) {
            self.widgets[idx].col = col;
            self.widgets[idx].row = row;
            self.save();
            return true;
        }

        if let Some(other_idx) = self.find_swappable(instance_id, cand, old_rect) {
            self.widgets[idx].col = col;
            self.widgets[idx].row = row;
            self.widgets[other_idx].col = old_rect.col;
            self.widgets[other_idx].row = old_rect.row;
            self.save();
            return true;
        }

        false
    }

    /// Steps the moving widget to the next/previous valid slot (for rotary dial navigation).
    pub fn step_move_widget(&mut self, instance_id: &str, delta: i32) -> bool {
        let slots = self.valid_move_slots(instance_id);
        if slots.len() <= 1 {
            return false;
        }
        let cur = slots.iter().position(|s| s.is_current).unwrap_or(0);
        let len = slots.len() as isize;
        let next = ((cur as isize + delta as isize).rem_euclid(len)) as usize;
        let slot = slots[next];
        self.move_widget(instance_id, slot.col, slot.row)
    }

    /// Returns whether `instance_id` has at least one other supported size that currently fits.
    pub fn can_resize(&self, instance_id: &str) -> bool {
        self.next_fitting_size(instance_id).is_some()
    }

    /// Finds the next supported size after the widget's current size that can fit on the grid.
    pub fn next_fitting_size(&self, instance_id: &str) -> Option<(WidgetSize, u8, u8)> {
        let w = self.widgets.iter().find(|w| w.instance_id == instance_id)?;
        let sizes = self.supported_sizes(w);
        if sizes.len() <= 1 {
            return None;
        }
        let cur_idx = sizes.iter().position(|&s| s == w.size).unwrap_or(0);
        let occupied = self.occupied_except(instance_id);

        for offset in 1..sizes.len() {
            let candidate_size = sizes[(cur_idx + offset) % sizes.len()];
            // Prefer keeping the widget's current origin if it fits there.
            if grid::fits(&Rect::new(w.col, w.row, candidate_size), &occupied) {
                return Some((candidate_size, w.col, w.row));
            }
            // Otherwise, try shifting left/up to the nearest valid origin.
            if let Some((col, row)) = nearest_free(w.col, w.row, candidate_size, &occupied) {
                return Some((candidate_size, col, row));
            }
        }
        None
    }

    /// Cycles `instance_id` to its next fitting supported size. Returns the new `WidgetSize`.
    pub fn cycle_resize(&mut self, instance_id: &str) -> Option<WidgetSize> {
        let (new_size, col, row) = self.next_fitting_size(instance_id)?;
        let w = self.widgets.iter_mut().find(|w| w.instance_id == instance_id)?;
        w.size = new_size;
        w.col = col;
        w.row = row;
        self.save();
        Some(new_size)
    }
}

fn nearest_free(pref_col: u8, pref_row: u8, size: WidgetSize, occupied: &[Rect]) -> Option<(u8, u8)> {
    grid::candidate_positions(size)
        .into_iter()
        .filter(|&(c, r)| grid::fits(&Rect::new(c, r, size), occupied))
        .min_by_key(|&(c, r)| {
            (c as i16 - pref_col as i16).abs() + (r as i16 - pref_row as i16).abs() * 2
        })
}

fn load_persisted(path: &Path) -> Option<PersistedLayout> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub fn default_layout() -> Vec<PlacedWidget> {
    vec![
        PlacedWidget {
            instance_id: "w-clock".into(),
            source: WidgetSource::Builtin {
                builtin: BuiltinKind::Clock,
            },
            page: 0,
            col: 0,
            row: 0,
            size: WidgetSize::Medium3x1,
        },
        PlacedWidget {
            instance_id: "w-weather".into(),
            source: WidgetSource::Builtin {
                builtin: BuiltinKind::Weather,
            },
            page: 0,
            col: 3,
            row: 0,
            size: WidgetSize::Medium3x1,
        },
        PlacedWidget {
            instance_id: "w-media".into(),
            source: WidgetSource::Builtin {
                builtin: BuiltinKind::NowPlaying,
            },
            page: 0,
            col: 0,
            row: 1,
            size: WidgetSize::Medium3x1,
        },
        PlacedWidget {
            instance_id: "w-home".into(),
            source: WidgetSource::QuickJs {
                app_id: DEFAULT_HA_APP_ID,
                widget_id: "room-lights".into(),
            },
            page: 0,
            col: 3,
            row: 1,
            size: WidgetSize::Medium3x1,
        },
    ]
}

fn loading_placeholder(title: &str, widget_id: &str) -> WidgetNode {
    WidgetNode::Column {
        gap: 4,
        children: vec![
            WidgetNode::Text {
                value: title.to_uppercase(),
                style: WidgetTextStyle::Caption,
                color: WidgetColor::Muted,
            },
            WidgetNode::Text {
                value: format!("Loading {widget_id}…"),
                style: WidgetTextStyle::Body,
                color: WidgetColor::Muted,
            },
        ],
    }
}

fn default_ha_placeholder() -> WidgetNode {
    WidgetNode::Row {
        gap: 0,
        space_between: true,
        children: vec![
            WidgetNode::Column {
                gap: 4,
                children: vec![
                    WidgetNode::Text {
                        value: "HOME ASSISTANT".into(),
                        style: WidgetTextStyle::Caption,
                        color: WidgetColor::Muted,
                    },
                    WidgetNode::Text {
                        value: "Living Room".into(),
                        style: WidgetTextStyle::Title,
                        color: WidgetColor::Primary,
                    },
                    WidgetNode::Text {
                        value: "Lights On · 80%".into(),
                        style: WidgetTextStyle::Body,
                        color: WidgetColor::Amber,
                    },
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

#[cfg(test)]
mod tests {
    use super::*;
    use superbird_protocol::AppManifest;

    fn ha_manifest() -> AppManifest {
        AppManifest {
            id: DEFAULT_HA_APP_ID,
            name: "Home Assistant".into(),
            version: "0.1.0".into(),
            icon: "assets/icon.png".into(),
            description: "Smart home".into(),
            app: None,
            widgets: vec![WidgetDecl {
                id: "room-lights".into(),
                title: "Room Lights".into(),
                entry: "widgets/lights.mjs".into(),
                sizes: vec![WidgetSize::Small2x1, WidgetSize::Medium3x1, WidgetSize::Large3x2],
                refresh_seconds: 30,
            }],
            permissions: vec![],
            config: vec![],
        }
    }

    #[test]
    fn move_swaps_two_equal_sized_widgets_on_full_grid() {
        let mut st = HomescreenState::new(None);
        // Default layout fills all 12 cells with four 3x1 widgets.
        assert!(st.move_widget("w-home", 0, 0));
        let home = st.widgets.iter().find(|w| w.instance_id == "w-home").unwrap();
        let clock = st.widgets.iter().find(|w| w.instance_id == "w-clock").unwrap();
        assert_eq!((home.col, home.row), (0, 0));
        assert_eq!((clock.col, clock.row), (3, 1));
    }

    #[test]
    fn resize_and_add_widget_flow() {
        let mut st = HomescreenState::new(None);
        st.apply_apps(vec![ha_manifest()]);

        // On full 6x2 grid, w-home (3x1) can shrink to 2x1.
        let new_size = st.cycle_resize("w-home");
        assert_eq!(new_size, Some(WidgetSize::Small2x1));

        // Remove weather (3x1 at 3,0) so we have room to grow w-home to 3x2 or add a new widget.
        assert!(st.remove_widget("w-weather").is_some());

        // Add another Room Lights QuickJS widget from catalog.
        let cat_id = format!("qjs:{}:room-lights", DEFAULT_HA_APP_ID);
        let added = st.add_from_catalog(&cat_id).expect("should fit in freed 3x1 slot");
        assert!(added.is_quickjs());
        assert_eq!((added.col, added.row), (3, 0));
    }

    #[test]
    fn snapshot_updates_quickjs_tree() {
        let mut st = HomescreenState::new(None);
        let tree = WidgetNode::Text {
            value: "Kitchen Off".into(),
            style: WidgetTextStyle::Title,
            color: WidgetColor::Muted,
        };
        st.apply_snapshot(WidgetSnapshot {
            instance_id: "w-home".into(),
            app_id: DEFAULT_HA_APP_ID,
            widget_id: "room-lights".into(),
            size: WidgetSize::Medium3x1,
            tree: tree.clone(),
        });
        let w = st.widgets.iter().find(|w| w.instance_id == "w-home").unwrap();
        assert_eq!(st.render_tree(w, "10:42", "Mon"), tree);
    }
}
