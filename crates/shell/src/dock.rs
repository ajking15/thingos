//! The 5-slot dock. Slots are pinned to first-party apps (matching top buttons 1–4 plus
//! Settings). Both the rendered icons and the launch handler use [`dock_slots`], so what
//! the user sees is always what launches.
//!
//! Spotify, Weather, Calendar, Settings and Assistant are native shell screens
//! (`crate::apps`), so they are always available; Home (Home Assistant) is a web app and
//! appears only when installed.

use superbird_protocol::AppManifest;
use uuid::Uuid;

/// Look of a pinned slot: (app id, fallback name, icon id, background ARGB, icon ARGB).
const PINNED: [(&str, &str, &str, u32, u32); 5] = [
    ("019a4f12-8b3c-7000-8000-000000000010", "Spotify", "music", 0xFF1DB954, 0xFFFFFFFF),
    ("019a4f12-8b3c-7000-8000-000000000001", "Home", "home", 0xFFF59E0B, 0xFFFFFFFF),
    ("019a4f12-8b3c-7000-8000-000000000002", "Weather", "cloud-sun", 0xFF0EA5E9, 0xFFFFFFFF),
    ("019a4f12-8b3c-7000-8000-000000000003", "Calendar", "calendar", 0xFFF1F5F9, 0xFF0F172A),
    ("019a4f12-8b3c-7000-8000-000000000004", "Settings", "settings", 0xFF475569, 0xFFFFFFFF),
];

#[derive(Debug, Clone, PartialEq)]
pub struct DockSlot {
    /// Installed app this slot launches; `None` if the pinned app is not installed.
    pub app_id: Option<Uuid>,
    pub name: String,
    pub icon: &'static str,
    pub bg: u32,
    pub fg: u32,
    pub frozen: bool,
    pub running: bool,
}

pub fn dock_slots(apps: &[AppManifest], active_app_id: Option<Uuid>, app_frozen: bool) -> Vec<DockSlot> {
    PINNED
        .iter()
        .map(|&(raw_id, fallback_name, icon, bg, fg)| {
            let id = Uuid::parse_str(raw_id).ok();
            let native = id.and_then(crate::apps::Screen::for_app).is_some();
            let installed = id.and_then(|id| apps.iter().find(|a| a.id == id));
            let app_id = if native { id } else { installed.map(|a| a.id) };
            let is_active = app_id.is_some() && app_id == active_app_id;
            DockSlot {
                app_id,
                name: if native {
                    fallback_name.to_string()
                } else {
                    installed.map_or_else(|| fallback_name.to_string(), |a| a.name.clone())
                },
                icon,
                bg,
                fg,
                frozen: is_active && app_frozen,
                running: is_active && !app_frozen,
            }
        })
        .collect()
}

/// Background colours for apps without a pinned style, picked deterministically per app.
const PALETTE: [u32; 6] = [0xFF6366F1, 0xFFEC4899, 0xFF14B8A6, 0xFFEF4444, 0xFF8B5CF6, 0xFF0EA5E9];

/// One tile in the App Library.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryTile {
    pub app_id: Uuid,
    pub name: String,
    /// Bundled icon id, or empty to show `letter` instead.
    pub icon: &'static str,
    pub letter: String,
    pub bg: u32,
    pub fg: u32,
    pub frozen: bool,
    pub running: bool,
}

/// The native screens plus every installed app that has a full-screen entry,
/// alphabetically. Pinned first-party apps keep their dock look; others get their initial
/// on a stable colour.
pub fn library_tiles(apps: &[AppManifest], active_app_id: Option<Uuid>, app_frozen: bool) -> Vec<LibraryTile> {
    let native = crate::apps::Screen::ALL.iter().map(|s| {
        let (bg, fg) = s.colors();
        LibraryTile {
            app_id: s.app_id(),
            name: s.name().to_string(),
            icon: s.icon(),
            letter: String::new(),
            bg,
            fg,
            frozen: false,
            running: false,
        }
    });
    let mut tiles: Vec<LibraryTile> = apps
        .iter()
        .filter(|a| a.app.is_some() && crate::apps::Screen::for_app(a.id).is_none())
        .map(|a| {
            let pinned = PINNED
                .iter()
                .find(|(raw, ..)| Uuid::parse_str(raw).ok() == Some(a.id));
            let (icon, bg, fg) = match pinned {
                Some(&(_, _, icon, bg, fg)) => (icon, bg, fg),
                None => ("", PALETTE[(a.id.as_u128() % PALETTE.len() as u128) as usize], 0xFFFFFFFF),
            };
            let is_active = Some(a.id) == active_app_id;
            LibraryTile {
                app_id: a.id,
                name: a.name.clone(),
                icon,
                letter: a.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default(),
                bg,
                fg,
                frozen: is_active && app_frozen,
                running: is_active && !app_frozen,
            }
        })
        .collect();
    tiles.extend(native);
    tiles.sort_by_key(|t| t.name.to_lowercase());
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> AppManifest {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "version": "1.0.0", "icon": "assets/icon.png",
            "app": { "entry": "app/index.html" }
        }))
        .unwrap()
    }

    #[test]
    fn pinned_slots_resolve_installed_apps_and_keep_order() {
        let apps = vec![
            app("019a4f12-8b3c-7000-8000-000000000002", "Weather"),
            app("019a4f12-8b3c-7000-8000-000000000010", "Spotify"),
        ];
        let slots = dock_slots(&apps, None, false);
        assert_eq!(slots.len(), 5);
        assert_eq!(slots[0].icon, "music");
        assert_eq!(slots[0].app_id, Some(apps[1].id));
        assert_eq!(slots[2].app_id, Some(apps[0].id));
        assert_eq!(slots[1].app_id, None, "Home is not installed");
        assert_eq!(slots[1].name, "Home");
    }

    #[test]
    fn native_slots_work_without_an_installed_bundle() {
        let slots = dock_slots(&[], None, false);
        let names: Vec<_> = slots.iter().map(|s| (s.name.as_str(), s.app_id.is_some())).collect();
        assert_eq!(
            names,
            [("Spotify", true), ("Home", false), ("Weather", true), ("Calendar", true), ("Settings", true)]
        );
    }

    #[test]
    fn active_app_is_marked_frozen_or_running() {
        let spotify = app("019a4f12-8b3c-7000-8000-000000000010", "Spotify");
        let id = spotify.id;
        let apps = vec![spotify];
        let frozen = dock_slots(&apps, Some(id), true);
        assert!(frozen[0].frozen && !frozen[0].running);
        let running = dock_slots(&apps, Some(id), false);
        assert!(running[0].running && !running[0].frozen);
        assert!(dock_slots(&apps, None, true).iter().all(|s| !s.frozen && !s.running));
    }

    #[test]
    fn dock_icons_are_bundled() {
        for (_, _, icon, _, _) in PINNED {
            assert_eq!(crate::tree_layout::icon_id(icon), Some(icon));
        }
    }

    #[test]
    fn library_lists_launchable_apps_alphabetically() {
        let mut widget_only = app("019a4f12-8b3c-7000-8000-0000000000aa", "Zeta Widgets");
        widget_only.app = None;
        let apps = vec![
            app("019a4f12-8b3c-7000-8000-000000000010", "Spotify"),
            app("019a4f12-8b3c-7000-8000-0000000000bb", "pomodoro"),
            widget_only,
        ];
        let tiles = library_tiles(&apps, None, false);
        let names: Vec<_> = tiles.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["Assistant", "Calendar", "pomodoro", "Settings", "Spotify", "Weather"],
            "native screens are always listed, once; widget-only apps are excluded"
        );
        let pomodoro = &tiles[2];
        assert_eq!(pomodoro.icon, "", "third-party app uses its initial");
        assert_eq!(pomodoro.letter, "P");
        assert_eq!(tiles[4].icon, "music", "Spotify keeps its dock style");
    }
}
