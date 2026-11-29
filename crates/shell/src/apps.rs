//! Native first-party app screens: Now Playing (Spotify / Bluetooth), Weather, Calendar,
//! Settings and Assistant.
//!
//! They are drawn by the shell (`ui/apps.slint`) instead of a WebView, so they add almost no
//! RAM on the 512 MB Car Thing, open instantly and work on the host too. This module holds
//! the navigation state, builds the screens' view data from `HomescreenState`, and maps the
//! dial, its click and Back onto each screen.

use std::time::Instant;

use superbird_protocol::{
    AgendaItem, BluetoothDevice, BluetoothState, DayForecast, NetworkLink, ShellCommand, SpotifyDeviceInfo, SpotifyLinkState,
    VoicePhase, WeatherState,
};
use uuid::Uuid;

/// A native screen. The numbers match `AppData.screen` in `ui/apps.slint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    NowPlaying = 1,
    Weather = 2,
    Calendar = 3,
    Settings = 4,
    Assistant = 5,
}

const SPOTIFY_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000010";
const WEATHER_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000002";
const CALENDAR_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000003";
const SETTINGS_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000004";
/// The Assistant has no bundle; this id only identifies its App Library tile.
const ASSISTANT_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000020";

impl Screen {
    pub const ALL: [Screen; 5] = [Self::NowPlaying, Self::Weather, Self::Calendar, Self::Settings, Self::Assistant];

    pub fn app_id(self) -> Uuid {
        let raw = match self {
            Self::NowPlaying => SPOTIFY_APP_ID,
            Self::Weather => WEATHER_APP_ID,
            Self::Calendar => CALENDAR_APP_ID,
            Self::Settings => SETTINGS_APP_ID,
            Self::Assistant => ASSISTANT_APP_ID,
        };
        Uuid::parse_str(raw).expect("valid built-in app id")
    }

    /// The native screen that replaces this first-party app id, if any.
    pub fn for_app(id: Uuid) -> Option<Screen> {
        Self::ALL.into_iter().find(|s| s.app_id() == id)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::NowPlaying => "Spotify",
            Self::Weather => "Weather",
            Self::Calendar => "Calendar",
            Self::Settings => "Settings",
            Self::Assistant => "Assistant",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::NowPlaying => "music",
            Self::Weather => "cloud-sun",
            Self::Calendar => "calendar",
            Self::Settings => "settings",
            Self::Assistant => "mic",
        }
    }

    /// (background, icon) ARGB, matching the dock.
    pub fn colors(self) -> (u32, u32) {
        match self {
            Self::NowPlaying => (0xFF1DB954, 0xFFFFFFFF),
            Self::Weather => (0xFF0EA5E9, 0xFFFFFFFF),
            Self::Calendar => (0xFFF1F5F9, 0xFF0F172A),
            Self::Settings => (0xFF475569, 0xFFFFFFFF),
            Self::Assistant => (0xFF6366F1, 0xFFFFFFFF),
        }
    }
}

/// Navigation state of the open screen.
#[derive(Debug, Clone, Default)]
pub struct Nav {
    pub screen: Option<Screen>,
    /// Item the dial points at: weather day, calendar event, settings row.
    pub focus: i32,
    /// Settings: the dial is scrubbing the focused slider.
    pub adjusting: bool,
    /// Now Playing: Spotify Connect device sheet.
    pub devices_open: bool,
    pub devices_loading: bool,
    pub device_focus: i32,
    /// Settings: Bluetooth sheet (item 0 is the on/off switch, then devices).
    pub bt_open: bool,
    pub bt_focus: i32,
}

impl Nav {
    pub fn open(&mut self, screen: Screen) {
        *self = Nav { screen: Some(screen), ..Nav::default() };
    }

    pub fn close(&mut self) {
        *self = Nav::default();
    }
}

/// What a dial click / Back / touch asks the shell to do beyond updating `Nav`.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    None,
    Send(ShellCommand),
    /// Change the volume by this many percent (shows the HUD).
    Volume(i32),
    SetVolume(i32),
    SetBrightness(i32),
    Toast(String),
    NextWallpaper,
    FreeRam,
    /// Ask "set up a phone again?" (the dialog confirms on the device).
    ConfirmSetup,
    VoiceToggle,
    Open(Screen),
}

// ---------------------------------------------------------------------------------------
// Settings rows

pub const ROW_PHONE: i32 = 0;
#[cfg_attr(not(test), allow(dead_code))]
pub const ROW_INTERNET: i32 = 1;
pub const ROW_BRIGHTNESS: i32 = 2;
pub const ROW_WALLPAPER: i32 = 3;
pub const ROW_SPOTIFY: i32 = 4;
pub const ROW_ASSISTANT: i32 = 5;
pub const ROW_SETUP: i32 = 6;
pub const ROW_MEMORY: i32 = 7;
#[cfg_attr(not(test), allow(dead_code))]
pub const ROW_ABOUT: i32 = 8;
pub const SETTINGS_ROWS: i32 = 9;

#[derive(Debug, Clone, PartialEq)]
pub struct SettingRow {
    pub icon: &'static str,
    pub title: &'static str,
    pub value: String,
    /// 0 info, 1 slider, 2 action
    pub kind: i32,
    pub pct: i32,
    pub detail: String,
    pub action_label: String,
}

/// Inputs for the Settings rows.
pub struct SettingsInfo<'a> {
    pub bt_powered: bool,
    pub phone: Option<&'a str>,
    pub phone_connected: bool,
    pub device_name: &'a str,
    pub network: NetworkLink,
    pub brightness: u8,
    pub wallpaper: &'a str,
    pub spotify: &'a SpotifyLinkState,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    pub version: &'a str,
    pub slot: &'a str,
}

pub fn settings_rows(i: &SettingsInfo<'_>) -> Vec<SettingRow> {
    let row = |icon, title, value: String, kind, detail: String, action: &str| SettingRow {
        icon,
        title,
        value,
        kind,
        pct: 0,
        detail,
        action_label: action.to_string(),
    };
    let phone_value = match (i.bt_powered, i.phone, i.phone_connected) {
        (false, _, _) => "Off".to_string(),
        (true, Some(p), true) => format!("{p} · Connected"),
        (true, Some(p), false) => format!("{p} · Not connected"),
        (true, None, _) => "On · No phone".to_string(),
    };
    let net = match i.network {
        NetworkLink::BtPan => "Online via phone",
        NetworkLink::Usb => "USB link",
        NetworkLink::Wifi => "Online via Wi-Fi",
        NetworkLink::Other => "Online",
        NetworkLink::Offline => "Offline",
    };
    let spotify_value = if i.spotify.authenticated {
        match &i.spotify.active_device {
            Some(d) => format!("Connected · {d}"),
            None => "Connected".to_string(),
        }
    } else if i.spotify.link_url.is_some() {
        "Scan the code".to_string()
    } else {
        "Not connected".to_string()
    };
    let mut brightness = row(
        "sun",
        "Brightness",
        String::new(),
        1,
        "Screen brightness. The screen also dims and sleeps on its own when idle; touch it or press any button to wake it.".into(),
        "Adjust",
    );
    brightness.pct = i.brightness as i32;
    vec![
        row(
            "bluetooth",
            "Bluetooth",
            phone_value,
            2,
            format!(
                "Your phone gives the Car Thing internet (Bluetooth tethering), Now Playing and the voice assistant. \
                 Open to turn Bluetooth on or off and pair a phone: pick it from the nearby list (iPhone: keep \
                 Settings → Bluetooth open on it), or choose “{}” on an Android phone.",
                i.device_name
            ),
            "Open",
        ),
        row(
            "globe",
            "Internet",
            net.to_string(),
            0,
            "There's no Wi-Fi radio in the Car Thing: it goes online through your phone. Turn on Bluetooth tethering \
             (Android) or Personal Hotspot (iPhone) and it connects by itself."
                .into(),
            "",
        ),
        brightness,
        row(
            "grid",
            "Wallpaper",
            i.wallpaper.to_string(),
            2,
            "Wallpapers rotate during the day. Add your own 800×480 photos to the wallpapers folder on the device.".into(),
            "Next wallpaper",
        ),
        row(
            "music",
            "Spotify",
            spotify_value,
            2,
            if i.spotify.authenticated {
                "Album art, Spotify Connect devices and playback control. Now Playing also works over Bluetooth without it."
                    .into()
            } else {
                "Connect your Spotify account for album art and to switch playback between your devices. You'll finish \
                 on your phone (scan the code)."
                    .into()
            },
            if i.spotify.authenticated { "Disconnect" } else { "Connect" },
        ),
        row(
            "mic",
            "Assistant",
            "Long-press the dial".to_string(),
            2,
            "Talk to Siri or Google Assistant through the Car Thing's microphones. Long-press the dial from any screen, \
             or tap the mic in the top bar."
                .into(),
            "Open",
        ),
        row(
            "phone",
            "Phone setup",
            "Time zone, city, calendar".to_string(),
            2,
            "Change the time zone, weather city or calendar link, or set up with a different phone. You'll confirm on \
             this screen, then finish on your phone."
                .into(),
            "Set up again",
        ),
        row(
            "thermometer",
            "Memory",
            format!("{} / {} MB", i.ram_used_mb, i.ram_total_mb),
            2,
            "Apps you leave stay paused in memory so they reopen instantly. Free memory closes them.".into(),
            "Free memory",
        ),
        row(
            "star",
            "About",
            format!("ThingOS {} · Slot {}", i.version, i.slot),
            0,
            format!("{} running ThingOS {}. System updates install to the inactive slot ({}).", i.device_name, i.version, if i.slot == "A" { "B" } else { "A" }),
            "",
        ),
    ]
}

/// Dial click on a Settings row.
pub fn settings_activate(nav: &mut Nav, row: i32, spotify: &SpotifyLinkState) -> Effect {
    match row {
        ROW_PHONE => {
            nav.bt_open = true;
            nav.bt_focus = 0;
            Effect::Send(ShellCommand::BluetoothScan { on: true })
        }
        ROW_BRIGHTNESS => {
            nav.adjusting = !nav.adjusting;
            Effect::None
        }
        ROW_WALLPAPER => Effect::NextWallpaper,
        ROW_SPOTIFY if spotify.authenticated => Effect::Send(ShellCommand::SpotifyLogout),
        ROW_SPOTIFY if spotify.link_url.is_some() => Effect::Send(ShellCommand::SpotifyLinkCancel),
        ROW_SPOTIFY => Effect::Send(ShellCommand::SpotifyLinkStart),
        ROW_ASSISTANT => Effect::Open(Screen::Assistant),
        ROW_SETUP => Effect::ConfirmSetup,
        ROW_MEMORY => Effect::FreeRam,
        _ => Effect::None,
    }
}

// ---------------------------------------------------------------------------------------
// Input

/// Dial turn on the open screen. `media_volume` and `brightness` are the current values.
pub fn on_dial(nav: &mut Nav, delta: i32, brightness: u8, counts: Counts) -> Effect {
    let Some(screen) = nav.screen else { return Effect::None };
    match screen {
        Screen::NowPlaying if nav.devices_open => {
            if counts.devices > 0 {
                nav.device_focus = (nav.device_focus + delta).rem_euclid(counts.devices);
            }
            Effect::None
        }
        Screen::NowPlaying => Effect::Volume(delta * 4),
        Screen::Weather => {
            nav.focus = (nav.focus + delta).clamp(0, (counts.days - 1).max(0));
            Effect::None
        }
        Screen::Calendar => {
            nav.focus = (nav.focus + delta).clamp(0, (counts.events - 1).max(0));
            Effect::None
        }
        Screen::Settings if nav.bt_open => {
            nav.bt_focus = (nav.bt_focus + delta).clamp(0, counts.bt_devices);
            Effect::None
        }
        Screen::Settings if nav.adjusting && nav.focus == ROW_BRIGHTNESS => {
            Effect::SetBrightness((brightness as i32 + delta * 5).clamp(10, 100))
        }
        Screen::Settings => {
            nav.focus = (nav.focus + delta).clamp(0, SETTINGS_ROWS - 1);
            Effect::None
        }
        Screen::Assistant => Effect::None,
    }
}

/// Item counts the dial needs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counts {
    pub days: i32,
    pub events: i32,
    pub devices: i32,
    /// Devices in the Settings → Bluetooth sheet.
    pub bt_devices: i32,
}

/// Dial click on the open screen.
pub fn on_click(nav: &mut Nav, spotify: &SpotifyLinkState, devices: &[SpotifyDeviceInfo], bt: &BluetoothState) -> Effect {
    let Some(screen) = nav.screen else { return Effect::None };
    match screen {
        Screen::NowPlaying if nav.devices_open => match devices.get(nav.device_focus.max(0) as usize) {
            Some(d) => {
                nav.devices_open = false;
                Effect::Send(ShellCommand::SpotifyTransfer { device_id: d.id.clone() })
            }
            None => Effect::None,
        },
        Screen::NowPlaying => Effect::Send(ShellCommand::MediaTogglePlay),
        Screen::Weather | Screen::Calendar => Effect::Send(ShellCommand::RefreshToday),
        Screen::Settings if nav.bt_open => bt_activate(nav.bt_focus, bt),
        Screen::Settings => settings_activate(nav, nav.focus, spotify),
        Screen::Assistant => Effect::VoiceToggle,
    }
}

/// Back: closes the innermost thing first. Returns the effect and whether the screen closed.
pub fn on_back(nav: &mut Nav, spotify: &SpotifyLinkState) -> Effect {
    match nav.screen {
        None => Effect::None,
        Some(Screen::NowPlaying) if nav.devices_open => {
            nav.devices_open = false;
            Effect::None
        }
        Some(Screen::Settings) if nav.bt_open => {
            nav.bt_open = false;
            Effect::Send(ShellCommand::BluetoothScan { on: false })
        }
        Some(Screen::Settings) if nav.adjusting => {
            nav.adjusting = false;
            Effect::None
        }
        Some(Screen::Settings) if spotify.link_url.is_some() => Effect::Send(ShellCommand::SpotifyLinkCancel),
        Some(_) => {
            nav.close();
            Effect::None
        }
    }
}

/// Click in the Bluetooth sheet: item 0 flips the radio; a device pairs (unpaired) or
/// reconnects (paired, not connected).
pub fn bt_activate(item: i32, bt: &BluetoothState) -> Effect {
    if item <= 0 {
        return Effect::Send(ShellCommand::BluetoothSetPower { on: !bt.powered });
    }
    if !bt.powered || bt.pairing_with.is_some() {
        return Effect::None;
    }
    match bt.devices.get(item as usize - 1) {
        Some(d) if !d.paired => Effect::Send(ShellCommand::PairPhone { address: d.address.clone() }),
        // A phone paired while its tethering was off never offers internet: forget it so it
        // can be paired again with tethering on.
        Some(d) if d.is_phone && !d.can_tether => Effect::Send(ShellCommand::BluetoothForget { address: d.address.clone() }),
        // The last connect failed (often because the phone forgot this Car Thing): forget it
        // here too so the two can pair again.
        Some(d) if d.paired && d.connect_failed => Effect::Send(ShellCommand::BluetoothForget { address: d.address.clone() }),
        Some(d) if !d.connected => Effect::Send(ShellCommand::BluetoothConnect { address: d.address.clone() }),
        _ => Effect::None,
    }
}

/// Status line for a device in the Bluetooth sheet.
pub fn bt_device_status(d: &BluetoothDevice, pairing_with: Option<&str>) -> &'static str {
    if pairing_with == Some(d.name.as_str()) {
        "Pairing…"
    } else if d.paired && d.is_phone && !d.can_tether {
        "No internet sharing · click to forget, then pair again"
    } else if d.connected {
        "Connected"
    } else if d.paired && d.connect_failed {
        "Couldn't connect · click to forget, then pair again"
    } else if d.paired && d.is_phone {
        "Paired · turn on its hotspot / Bluetooth tethering"
    } else if d.paired {
        "Paired · click to connect"
    } else {
        "Click to pair"
    }
}

/// The speaker button on Now Playing: device list when Spotify is linked, else Settings.
pub fn toggle_devices(nav: &mut Nav, spotify: &SpotifyLinkState) -> Effect {
    if !spotify.authenticated {
        nav.open(Screen::Settings);
        nav.focus = ROW_SPOTIFY;
        return Effect::Toast("Connect Spotify to play on your other devices".into());
    }
    nav.devices_open = !nav.devices_open;
    if nav.devices_open {
        nav.devices_loading = true;
        nav.device_focus = 0;
        Effect::Send(ShellCommand::SpotifyListDevices)
    } else {
        Effect::None
    }
}

// ---------------------------------------------------------------------------------------
// View data

pub fn fmt_ms(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Playback position now, extrapolated from the last report while playing.
pub fn live_position(position_ms: u64, duration_ms: u64, playing: bool, since: Option<Instant>) -> u64 {
    let extra = match (playing, since) {
        (true, Some(at)) => at.elapsed().as_millis() as u64,
        _ => 0,
    };
    let pos = position_ms + extra;
    if duration_ms > 0 { pos.min(duration_ms) } else { pos }
}

pub fn device_icon(kind: &str) -> &'static str {
    match kind.to_ascii_lowercase().as_str() {
        "smartphone" | "tablet" => "phone",
        "computer" => "grid",
        "tv" | "castvideo" | "cast_video" => "cast",
        _ => "speaker",
    }
}

/// (low, high) positions of each day on the week's range, for the range bars.
pub fn day_ranges(days: &[DayForecast]) -> Vec<(f32, f32)> {
    let lo = days.iter().map(|d| d.low).min().unwrap_or(0);
    let hi = days.iter().map(|d| d.high).max().unwrap_or(0);
    let span = (hi - lo).max(1) as f32;
    days.iter()
        .map(|d| ((d.low - lo) as f32 / span, (d.high - lo) as f32 / span))
        .collect()
}

pub fn weather_lines(w: &WeatherState) -> (String, String, String, String) {
    let wind_unit = if w.unit == "C" { "km/h" } else { "mph" };
    (
        format!("H:{}°  L:{}°", w.high, w.low),
        format!("Feels like {}°", w.feels_like),
        format!("{}%", w.humidity),
        format!("{} {wind_unit}", w.wind),
    )
}

pub const AGENDA_HEADER_H: f32 = 34.0;
pub const AGENDA_ROW_H: f32 = 68.0;

/// One list row for the Calendar screen.
#[derive(Debug, Clone, PartialEq)]
pub struct AgendaRow {
    pub header: Option<String>,
    pub event_index: i32,
    pub y: f32,
    pub item: Option<AgendaItem>,
}

/// Groups agenda items under day headings and lays them out (y offsets in px).
pub fn agenda_rows(items: &[AgendaItem]) -> (Vec<AgendaRow>, f32) {
    let mut rows = Vec::new();
    let mut y = 0.0;
    let mut last_day: Option<&str> = None;
    for (i, item) in items.iter().enumerate() {
        let day = if item.day.is_empty() { "Today" } else { item.day.as_str() };
        if last_day != Some(day) {
            rows.push(AgendaRow { header: Some(day.to_uppercase()), event_index: -1, y, item: None });
            y += AGENDA_HEADER_H;
            last_day = Some(day);
        }
        rows.push(AgendaRow { header: None, event_index: i as i32, y, item: Some(item.clone()) });
        y += AGENDA_ROW_H;
    }
    (rows, y)
}

/// Scroll offset that keeps the focused row (top `row_y`, height `row_h`) in view, a little
/// below the top, within a list of `content_h` shown in `view_h`.
pub fn scroll_for(row_y: f32, row_h: f32, content_h: f32, view_h: f32) -> f32 {
    let max = (content_h - view_h).max(0.0);
    let target = row_y - (view_h - row_h) * 0.35;
    target.clamp(0.0, max)
}

/// "builtin:Aurora" -> "Aurora"; a photo path -> its file name without extension.
pub fn wallpaper_label(key: Option<&str>) -> String {
    match key {
        None => "Default".into(),
        Some(k) => match k.strip_prefix("builtin:") {
            Some(name) => name.to_string(),
            None => std::path::Path::new(k)
                .file_stem()
                .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
                .unwrap_or_else(|| "Photo".into()),
        },
    }
}

pub fn voice_phase_id(p: VoicePhase) -> i32 {
    match p {
        VoicePhase::Idle => 0,
        VoicePhase::Connecting => 1,
        VoicePhase::Listening => 2,
        VoicePhase::Error => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spotify(auth: bool, linking: bool) -> SpotifyLinkState {
        SpotifyLinkState {
            configured: true,
            authenticated: auth,
            active_device: auth.then(|| "Kitchen".into()),
            link_url: linking.then(|| "http://10.0.0.2:8891/spotify?code=ABC123".into()),
            last_error: None,
        }
    }

    #[test]
    fn first_party_ids_map_to_screens() {
        for s in Screen::ALL {
            assert_eq!(Screen::for_app(s.app_id()), Some(s));
            assert_eq!(crate::tree_layout::icon_id(s.icon()), Some(s.icon()));
        }
        let home_assistant = Uuid::parse_str("019a4f12-8b3c-7000-8000-000000000001").unwrap();
        assert_eq!(Screen::for_app(home_assistant), None, "Home Assistant stays a web app");
    }

    #[test]
    fn now_playing_dial_is_volume_and_click_plays() {
        let mut nav = Nav::default();
        nav.open(Screen::NowPlaying);
        assert_eq!(on_dial(&mut nav, -2, 50, Counts::default()), Effect::Volume(-8));
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), Effect::Send(ShellCommand::MediaTogglePlay));
        assert_eq!(on_back(&mut nav, &spotify(false, false)), Effect::None);
        assert_eq!(nav.screen, None);
    }

    #[test]
    fn devices_sheet_needs_spotify_and_transfers_on_click() {
        let mut nav = Nav::default();
        nav.open(Screen::NowPlaying);
        let effect = toggle_devices(&mut nav, &spotify(false, false));
        assert!(matches!(effect, Effect::Toast(_)));
        assert_eq!((nav.screen, nav.focus), (Some(Screen::Settings), ROW_SPOTIFY), "jumps to Settings → Spotify");

        nav.open(Screen::NowPlaying);
        assert_eq!(toggle_devices(&mut nav, &spotify(true, false)), Effect::Send(ShellCommand::SpotifyListDevices));
        let devices = vec![
            SpotifyDeviceInfo { id: "a".into(), name: "Phone".into(), kind: "Smartphone".into(), is_active: true },
            SpotifyDeviceInfo { id: "b".into(), name: "Kitchen".into(), kind: "Speaker".into(), is_active: false },
        ];
        on_dial(&mut nav, 3, 50, Counts { devices: 2, ..Default::default() });
        assert_eq!(nav.device_focus, 1, "wraps");
        assert_eq!(
            on_click(&mut nav, &spotify(true, false), &devices, &BluetoothState::default()),
            Effect::Send(ShellCommand::SpotifyTransfer { device_id: "b".into() })
        );
        assert!(!nav.devices_open);
        assert_eq!(device_icon("Smartphone"), "phone");
        assert_eq!(device_icon("Speaker"), "speaker");
    }

    #[test]
    fn settings_rows_navigate_adjust_and_act() {
        let mut nav = Nav::default();
        nav.open(Screen::Settings);
        on_dial(&mut nav, 2, 60, Counts::default());
        assert_eq!(nav.focus, ROW_BRIGHTNESS);
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), Effect::None);
        assert!(nav.adjusting);
        assert_eq!(on_dial(&mut nav, 2, 60, Counts::default()), Effect::SetBrightness(70));
        assert_eq!(on_dial(&mut nav, -20, 60, Counts::default()), Effect::SetBrightness(10), "never fully dark");
        assert_eq!(on_back(&mut nav, &spotify(false, false)), Effect::None);
        assert!(!nav.adjusting && nav.screen.is_some(), "Back stops adjusting first");

        nav.focus = ROW_SPOTIFY;
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), Effect::Send(ShellCommand::SpotifyLinkStart));
        assert_eq!(on_click(&mut nav, &spotify(false, true), &[], &BluetoothState::default()), Effect::Send(ShellCommand::SpotifyLinkCancel));
        assert_eq!(on_back(&mut nav, &spotify(false, true)), Effect::Send(ShellCommand::SpotifyLinkCancel), "Back hides the QR");
        assert_eq!(on_click(&mut nav, &spotify(true, false), &[], &BluetoothState::default()), Effect::Send(ShellCommand::SpotifyLogout));
        nav.focus = ROW_PHONE;
        assert_eq!(
            on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()),
            Effect::Send(ShellCommand::BluetoothScan { on: true }),
            "opens the Bluetooth sheet and scans"
        );
        assert!(nav.bt_open);
        assert_eq!(on_back(&mut nav, &spotify(false, false)), Effect::Send(ShellCommand::BluetoothScan { on: false }));
        assert!(!nav.bt_open && nav.screen.is_some(), "Back closes the sheet first");
        for (row, effect) in [(ROW_WALLPAPER, Effect::NextWallpaper), (ROW_SETUP, Effect::ConfirmSetup), (ROW_MEMORY, Effect::FreeRam), (ROW_ASSISTANT, Effect::Open(Screen::Assistant))] {
            nav.focus = row;
            assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), effect);
        }
        on_dial(&mut nav, 50, 60, Counts::default());
        assert_eq!(nav.focus, SETTINGS_ROWS - 1, "stops at the last row");
    }

    #[test]
    fn bluetooth_sheet_toggles_power_pairs_and_connects() {
        let dev = |name: &str, paired, connected| BluetoothDevice {
            address: format!("AA:{name}"),
            name: name.into(),
            paired,
            connected,
            is_phone: true,
            can_tether: true,
            connect_failed: false,
        };
        let bt = BluetoothState {
            powered: true,
            devices: vec![dev("mine", true, true), dev("old", true, false), dev("new", false, false)],
            ..BluetoothState::default()
        };
        let mut nav = Nav::default();
        nav.open(Screen::Settings);
        settings_activate(&mut nav, ROW_PHONE, &spotify(false, false));
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &bt), Effect::Send(ShellCommand::BluetoothSetPower { on: false }));
        on_dial(&mut nav, 9, 60, Counts { bt_devices: 3, ..Default::default() });
        assert_eq!(nav.bt_focus, 3, "stops at the last device");
        assert_eq!(bt_activate(3, &bt), Effect::Send(ShellCommand::PairPhone { address: "AA:new".into() }));
        assert_eq!(bt_activate(2, &bt), Effect::Send(ShellCommand::BluetoothConnect { address: "AA:old".into() }));
        assert_eq!(bt_activate(1, &bt), Effect::None, "already connected");
        let off = BluetoothState { powered: false, ..bt.clone() };
        assert_eq!(bt_activate(3, &off), Effect::None, "nothing to pair with the radio off");
        assert_eq!(bt_activate(0, &off), Effect::Send(ShellCommand::BluetoothSetPower { on: true }));
        let busy = BluetoothState { pairing_with: Some("new".into()), ..bt.clone() };
        assert_eq!(bt_activate(3, &busy), Effect::None, "one pairing at a time");
        assert_eq!(bt_device_status(&bt.devices[2], Some("new")), "Pairing…");
        assert_eq!(bt_device_status(&bt.devices[1], None), "Paired · turn on its hotspot / Bluetooth tethering");
        let no_tether = BluetoothDevice { can_tether: false, ..bt.devices[1].clone() };
        assert_eq!(bt_device_status(&no_tether, None), "No internet sharing · click to forget, then pair again");
        let bt2 = BluetoothState { devices: vec![no_tether], ..bt.clone() };
        assert_eq!(bt_activate(1, &bt2), Effect::Send(ShellCommand::BluetoothForget { address: "AA:old".into() }));
        let failed = BluetoothDevice { connect_failed: true, ..bt.devices[1].clone() };
        assert_eq!(bt_device_status(&failed, None), "Couldn't connect · click to forget, then pair again");
        let bt3 = BluetoothState { devices: vec![failed], ..bt.clone() };
        assert_eq!(bt_activate(1, &bt3), Effect::Send(ShellCommand::BluetoothForget { address: "AA:old".into() }));
    }

    #[test]
    fn settings_rows_describe_the_device() {
        let sp = spotify(true, false);
        let rows = settings_rows(&SettingsInfo {
            bt_powered: true,
            phone: Some("Pixel 9"),
            phone_connected: true,
            device_name: "ThingOS-4F2A",
            network: NetworkLink::BtPan,
            brightness: 80,
            wallpaper: "Aurora",
            spotify: &sp,
            ram_used_mb: 140,
            ram_total_mb: 512,
            version: "0.1.0",
            slot: "A",
        });
        assert_eq!(rows.len() as i32, SETTINGS_ROWS);
        assert_eq!(rows[ROW_PHONE as usize].value, "Pixel 9 · Connected");
        assert_eq!(rows[ROW_INTERNET as usize].value, "Online via phone");
        assert_eq!((rows[ROW_BRIGHTNESS as usize].kind, rows[ROW_BRIGHTNESS as usize].pct), (1, 80));
        assert_eq!(rows[ROW_SPOTIFY as usize].value, "Connected · Kitchen");
        assert_eq!(rows[ROW_SPOTIFY as usize].action_label, "Disconnect");
        assert_eq!(rows[ROW_MEMORY as usize].value, "140 / 512 MB");
        assert!(rows[ROW_PHONE as usize].detail.contains("ThingOS-4F2A"));
    }

    #[test]
    fn weather_and_calendar_dial_clamp_and_click_refreshes() {
        let mut nav = Nav::default();
        nav.open(Screen::Weather);
        on_dial(&mut nav, 10, 0, Counts { days: 7, ..Default::default() });
        assert_eq!(nav.focus, 6);
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), Effect::Send(ShellCommand::RefreshToday));
        nav.open(Screen::Calendar);
        on_dial(&mut nav, -3, 0, Counts { events: 4, ..Default::default() });
        assert_eq!(nav.focus, 0);
        nav.open(Screen::Assistant);
        assert_eq!(on_click(&mut nav, &spotify(false, false), &[], &BluetoothState::default()), Effect::VoiceToggle);
    }

    #[test]
    fn agenda_groups_by_day_and_scrolls_to_focus() {
        let item = |day: &str, title: &str| AgendaItem {
            time: "9:00 AM".into(),
            title: title.into(),
            location: String::new(),
            day: day.into(),
            duration: "1h".into(),
        };
        let (rows, h) = agenda_rows(&[item("Today", "A"), item("Today", "B"), item("Tomorrow", "C")]);
        let shape: Vec<(Option<&str>, i32, f32)> = rows.iter().map(|r| (r.header.as_deref(), r.event_index, r.y)).collect();
        assert_eq!(
            shape,
            vec![(Some("TODAY"), -1, 0.0), (None, 0, 34.0), (None, 1, 102.0), (Some("TOMORROW"), -1, 170.0), (None, 2, 204.0)]
        );
        assert_eq!(h, 272.0);
        assert_eq!(scroll_for(34.0, 64.0, 272.0, 372.0), 0.0, "short lists don't scroll");
        let s = scroll_for(900.0, 64.0, 1400.0, 372.0);
        assert!(s > 700.0 && s < 900.0, "focused row lands in view: {s}");
        assert_eq!(scroll_for(1350.0, 64.0, 1400.0, 372.0), 1028.0, "clamped at the end");
    }

    #[test]
    fn helpers() {
        assert_eq!(fmt_ms(94_000), "1:34");
        assert_eq!(live_position(10_000, 12_000, false, Some(Instant::now())), 10_000);
        assert_eq!(live_position(11_900, 12_000, true, Some(Instant::now() - std::time::Duration::from_secs(5))), 12_000);
        assert_eq!(wallpaper_label(Some("builtin:Aurora")), "Aurora");
        assert_eq!(wallpaper_label(Some("/var/lib/thingos/wallpapers/beach_day.jpg")), "beach day");
        let days = vec![
            DayForecast { label: "Today".into(), high: 80, low: 60, icon: "sun".into(), condition: "Clear".into(), precip_pct: 0 },
            DayForecast { label: "Thu".into(), high: 70, low: 50, icon: "rain".into(), condition: "Rain".into(), precip_pct: 80 },
        ];
        assert_eq!(day_ranges(&days), vec![(1.0 / 3.0, 1.0), (0.0, 20.0 / 30.0)]);
    }
}
