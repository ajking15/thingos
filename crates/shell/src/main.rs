mod activity;
mod apps;
mod builtin;
mod clock;
mod qr;
mod dock;
mod grid;
mod ipc;
mod state;
mod tree_layout;
mod wallpaper;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Result;
use slint::{Model, ModelRc, SharedString, VecModel};
use superbird_protocol::{
    DaemonEvent, HardwareButton, InputEvent, NetworkLink, OnboardingStep, PressKind, ShellCommand, VoicePhase, WidgetColor,
    WidgetTextStyle,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::info;

use crate::ipc::IpcNotice;
use crate::state::{HomescreenState, WidgetSource};
use crate::tree_layout::{Prim, PrimKind};

slint::include_modules!();

const DOCK_SLOTS: i32 = 5;
/// Control Center rows reachable with the dial (2 sliders + 6 actions).
const CC_ROWS: i32 = 8;

/// Wallpaper rotation state. Two UI layers (a/b) alternate so changes crossfade.
struct WallpaperCtl {
    dir: Option<PathBuf>,
    list: Vec<wallpaper::Wallpaper>,
    index: usize,
    showing_b: bool,
}

impl WallpaperCtl {
    fn new(dir: Option<PathBuf>) -> Self {
        let list = wallpaper::discover(dir.as_deref());
        Self { dir, list, index: 0, showing_b: false }
    }

    /// Shows wallpaper `index` (wrapping), skipping photos that fail to decode.
    /// `fade` crossfades from the current one. Returns the name shown.
    fn show(&mut self, ui: &SuperbirdShell, index: usize, fade: bool) -> Option<String> {
        let backdrop = ui.global::<Backdrop>();
        for step in 0..self.list.len() {
            let i = (index + step) % self.list.len();
            let Some(loaded) = wallpaper::load(&self.list[i]) else {
                info!(wallpaper = %self.list[i].name(), "Skipping wallpaper that failed to load");
                continue;
            };
            let to_b = fade && !self.showing_b;
            if to_b {
                backdrop.set_image_b(loaded.image);
                backdrop.set_frosted_b(loaded.frosted);
            } else {
                backdrop.set_image_a(loaded.image);
                backdrop.set_frosted_a(loaded.frosted);
            }
            backdrop.set_show_b(to_b);
            self.showing_b = to_b;
            self.index = i;
            return Some(self.list[i].name());
        }
        None
    }

    /// Advances to the next wallpaper, re-scanning the photo folder first.
    fn next(&mut self, ui: &SuperbirdShell) -> Option<String> {
        let current = self.list.get(self.index).cloned();
        self.list = wallpaper::discover(self.dir.as_deref());
        let pos = current
            .and_then(|c| self.list.iter().position(|w| *w == c))
            .unwrap_or(self.index);
        self.show(ui, pos + 1, true)
    }
}

fn color_id(c: WidgetColor) -> i32 {
    match c {
        WidgetColor::Primary => 0,
        WidgetColor::Muted => 1,
        WidgetColor::Accent => 2,
        WidgetColor::Amber => 3,
        WidgetColor::Emerald => 4,
        WidgetColor::Rose => 5,
    }
}

fn prim_kind_id(k: PrimKind) -> i32 {
    match k {
        PrimKind::Text => 0,
        PrimKind::Icon => 1,
        PrimKind::Progress => 2,
        PrimKind::Toggle => 3,
        PrimKind::Button => 4,
        PrimKind::Artwork => 5,
    }
}

thread_local! {
    /// Last artwork file decoded for the shell: (path, image or `None` if it failed to load).
    /// Avoids re-decoding the same file on every UI refresh.
    static ARTWORK: RefCell<Option<(String, Option<slint::Image>)>> = const { RefCell::new(None) };
}

/// Decoded album art for `path` (the daemon's local cache file), if it loads.
fn artwork_image(path: Option<&str>) -> Option<slint::Image> {
    let path = path?;
    ARTWORK.with(|cache| {
        if let Some((cached, img)) = &*cache.borrow() {
            if cached == path {
                return img.clone();
            }
        }
        let img = slint::Image::load_from_path(std::path::Path::new(path)).ok();
        *cache.borrow_mut() = Some((path.to_string(), img.clone()));
        img
    })
}

thread_local! {
    /// Last QR code rendered for the onboarding screen: (url, image).
    static SETUP_QR: RefCell<Option<(String, slint::Image)>> = const { RefCell::new(None) };
}

/// "123456" -> "123 456" for easier comparison with the phone.
fn format_passkey(p: u32) -> String {
    let s = format!("{p:06}");
    format!("{} {}", &s[..3], &s[3..])
}

fn sync_onboarding(ui: &SuperbirdShell, st: &HomescreenState) {
    let Some(o) = &st.onboarding else {
        ui.set_onboarding_visible(false);
        return;
    };
    let step = match o.step {
        OnboardingStep::PairPhone => 0,
        OnboardingStep::ConnectInternet => 1,
        OnboardingStep::FinishOnPhone => 2,
        OnboardingStep::Done => {
            ui.set_onboarding_visible(false);
            return;
        }
    };
    ui.set_onboarding_visible(true);
    ui.set_onboarding_step(step);
    ui.set_onboarding_device(SharedString::from(o.device_name.as_str()));
    ui.set_onboarding_phone(SharedString::from(o.phone_name.as_deref().unwrap_or("your phone")));
    ui.set_onboarding_passkey(SharedString::from(o.passkey.map(format_passkey).unwrap_or_default()));
    ui.set_onboarding_code(SharedString::from(o.setup_code.as_str()));
    let names: Vec<SharedString> = o.nearby.iter().map(|p| SharedString::from(p.name.as_str())).collect();
    let focus = ui.get_onboarding_nearby_focus().clamp(0, (names.len() as i32 - 1).max(0));
    ui.set_onboarding_nearby_focus(focus);
    ui.set_onboarding_nearby(slint::ModelRc::new(slint::VecModel::from(names)));
    ui.set_onboarding_pairing_with(SharedString::from(o.pairing_with.as_deref().unwrap_or("")));
    ui.set_onboarding_pair_error(SharedString::from(o.pair_error.as_deref().unwrap_or("")));
    ui.set_onboarding_can_tether(o.phone_can_tether || o.phone_name.is_none());
    let (place, tz) = o.suggestion.as_ref().map(|g| (g.place.as_str(), g.timezone.as_str())).unwrap_or(("", ""));
    ui.set_onboarding_suggest_place(SharedString::from(place));
    ui.set_onboarding_suggest_tz(SharedString::from(tz.replace('_', " ")));
    let url = o.setup_url.clone().unwrap_or_default();
    ui.set_onboarding_url(SharedString::from(url.as_str()));
    if !url.is_empty() {
        let img = SETUP_QR.with(|cache| {
            if let Some((cached, img)) = &*cache.borrow() {
                if *cached == url {
                    return Some(img.clone());
                }
            }
            let img = qr::image(&url, 6)?;
            *cache.borrow_mut() = Some((url.clone(), img.clone()));
            Some(img)
        });
        if let Some(img) = img {
            ui.set_onboarding_qr(img);
        }
    }
}

thread_local! {
    /// Last Spotify link QR code: (url, image).
    static LINK_QR: RefCell<Option<(String, slint::Image)>> = const { RefCell::new(None) };
}

fn qr_cached(cache: &'static std::thread::LocalKey<RefCell<Option<(String, slint::Image)>>>, url: &str) -> Option<slint::Image> {
    cache.with(|c| {
        if let Some((cached, img)) = &*c.borrow() {
            if cached == url {
                return Some(img.clone());
            }
        }
        let img = qr::image(url, 4)?;
        *c.borrow_mut() = Some((url.to_string(), img.clone()));
        Some(img)
    })
}

fn shared(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

/// Item counts the dial needs on the open app screen.
fn app_counts(st: &HomescreenState) -> apps::Counts {
    apps::Counts {
        days: st.weather.as_ref().map_or(0, |w| w.daily.len() as i32),
        events: st.upcoming.len() as i32,
        devices: st.spotify_devices.len() as i32,
        bt_devices: st.bluetooth.devices.len() as i32,
    }
}

/// Fills `AppData` for the open native screen (cheap no-op when none is open).
fn sync_apps(ui: &SuperbirdShell, st: &HomescreenState) {
    let data = ui.global::<AppData>();
    let nav = &st.nav;
    let Some(screen) = nav.screen else {
        if data.get_screen() != 0 {
            data.set_screen(0);
        }
        return;
    };
    data.set_screen(screen as i32);
    data.set_clock(ui.get_clock_text());
    data.set_focus(nav.focus);
    match screen {
        apps::Screen::NowPlaying => {
            let m = &st.media;
            data.set_np_title(shared(&m.track_title));
            data.set_np_artist(shared(&m.artist));
            data.set_np_album(shared(&m.album));
            let art = artwork_image(m.artwork_file.as_deref());
            data.set_np_has_art(art.is_some());
            data.set_np_art(art.unwrap_or_default());
            data.set_np_playing(m.is_playing);
            let pos = apps::live_position(m.position_ms, m.duration_ms, m.is_playing, st.media_at);
            data.set_np_pos(shared(apps::fmt_ms(pos)));
            data.set_np_dur(shared(apps::fmt_ms(m.duration_ms)));
            data.set_np_progress(if m.duration_ms > 0 { pos as f32 / m.duration_ms as f32 } else { 0.0 });
            data.set_np_volume(m.volume_pct as i32);
            let phone = st.onboarding.as_ref().and_then(|o| o.phone_name.clone());
            let source = match (&st.spotify.active_device, st.spotify.authenticated, st.bluetooth_connected) {
                (Some(dev), true, _) => format!("Spotify · {dev}"),
                (_, _, true) => format!("Bluetooth · {}", phone.as_deref().unwrap_or("phone")),
                _ => String::new(),
            };
            data.set_np_source(shared(source));
            data.set_np_status(shared(if st.bluetooth_connected || st.spotify.authenticated {
                ""
            } else {
                "Connect your phone (Settings → Phone) to see what's playing"
            }));
            data.set_np_can_devices(st.spotify.authenticated);
            data.set_np_devices_open(nav.devices_open);
            data.set_np_devices_loading(nav.devices_loading);
            data.set_np_device_focus(nav.device_focus);
            let devices: Vec<UiDevice> = st
                .spotify_devices
                .iter()
                .map(|d| UiDevice { name: shared(&d.name), icon: shared(apps::device_icon(&d.kind)), active: d.is_active })
                .collect();
            data.set_np_devices(ModelRc::new(VecModel::from(devices)));
        }
        apps::Screen::Weather => match &st.weather {
            Some(w) => {
                data.set_w_has(true);
                data.set_w_city(shared(&w.city));
                data.set_w_temp(shared(format!("{}°", w.temp)));
                data.set_w_condition(shared(&w.condition));
                data.set_w_icon(shared(&w.icon));
                let (hilo, feels, humidity, wind) = apps::weather_lines(w);
                data.set_w_hilo(shared(hilo));
                data.set_w_feels(shared(feels));
                data.set_w_humidity(shared(humidity));
                data.set_w_wind(shared(wind));
                data.set_w_precip(shared(format!("{}%", w.precip_pct)));
                let pct = |p: u8| if p >= 20 { format!("{p}%") } else { String::new() };
                let hours: Vec<UiHour> = w
                    .hourly
                    .iter()
                    .map(|h| UiHour { label: shared(&h.label), temp: shared(format!("{}°", h.temp)), icon: shared(&h.icon), precip: shared(pct(h.precip_pct)) })
                    .collect();
                data.set_w_hours(ModelRc::new(VecModel::from(hours)));
                let days: Vec<UiDay> = w
                    .daily
                    .iter()
                    .zip(apps::day_ranges(&w.daily))
                    .map(|(d, (lo, hi))| UiDay {
                        label: shared(&d.label),
                        hi: shared(format!("{}°", d.high)),
                        lo: shared(format!("{}°", d.low)),
                        icon: shared(&d.icon),
                        condition: shared(&d.condition),
                        precip: shared(pct(d.precip_pct)),
                        lo_pos: lo,
                        hi_pos: hi,
                    })
                    .collect();
                data.set_w_days(ModelRc::new(VecModel::from(days)));
            }
            None => {
                data.set_w_has(false);
                data.set_w_city(shared(""));
                data.set_w_note(shared(st.weather_note.as_deref().unwrap_or("")));
            }
        },
        apps::Screen::Calendar => {
            let now = clock::now_local();
            data.set_c_weekday(shared(now.format("%A").to_string()));
            data.set_c_day(shared(now.format("%-d").to_string()));
            data.set_c_month(shared(now.format("%B %Y").to_string()));
            data.set_c_next_title(shared(st.next_event.as_ref().map(|e| e.title.as_str()).unwrap_or("")));
            data.set_c_next_time(shared(
                st.next_event
                    .as_ref()
                    .map(|e| if e.duration.is_empty() { e.time.clone() } else { format!("{} · {}", e.time, e.duration) })
                    .unwrap_or_default(),
            ));
            let (rows, content_h) = apps::agenda_rows(&st.upcoming);
            let note = st.agenda_note.clone().unwrap_or_default();
            let view_h = 388.0 - if !note.is_empty() && !rows.is_empty() { 44.0 } else { 16.0 };
            let scroll = rows
                .iter()
                .find(|r| r.event_index == nav.focus)
                .map(|r| apps::scroll_for(r.y, 64.0, content_h, view_h))
                .unwrap_or(0.0);
            let ui_rows: Vec<UiAgendaRow> = rows
                .iter()
                .map(|r| {
                    let it = r.item.clone().unwrap_or(superbird_protocol::AgendaItem {
                        time: String::new(),
                        title: String::new(),
                        location: String::new(),
                        day: String::new(),
                        duration: String::new(),
                    });
                    UiAgendaRow {
                        is_header: r.header.is_some(),
                        event_index: r.event_index,
                        y: r.y,
                        day: shared(r.header.as_deref().unwrap_or("")),
                        time: shared(&it.time),
                        title: shared(&it.title),
                        location: shared(&it.location),
                        duration: shared(&it.duration),
                    }
                })
                .collect();
            data.set_c_event_count(st.upcoming.len() as i32);
            data.set_c_rows(ModelRc::new(VecModel::from(ui_rows)));
            data.set_c_content_height(content_h);
            data.set_c_scroll(scroll);
            data.set_c_note(shared(note));
        }
        apps::Screen::Settings => {
            let phone = st.onboarding.as_ref().and_then(|o| o.phone_name.clone());
            let device = st.onboarding.as_ref().map(|o| o.device_name.clone()).unwrap_or_else(|| "ThingOS".into());
            let wallpaper = apps::wallpaper_label(st.wallpaper.as_deref());
            let rows = apps::settings_rows(&apps::SettingsInfo {
                bt_powered: st.bluetooth.powered,
                phone: phone.as_deref(),
                phone_connected: st.bluetooth_connected,
                device_name: &device,
                network: st.network,
                brightness: st.brightness_pct,
                wallpaper: &wallpaper,
                spotify: &st.spotify,
                ram_used_mb: st.ram_used_mb,
                ram_total_mb: st.ram_total_mb,
                version: if st.os_version.is_empty() { env!("CARGO_PKG_VERSION") } else { &st.os_version },
                slot: &st.active_slot,
            });
            let ui_rows: Vec<UiSettingRow> = rows
                .iter()
                .map(|r| UiSettingRow {
                    icon: shared(r.icon),
                    title: shared(r.title),
                    value: shared(&r.value),
                    kind: r.kind,
                    pct: r.pct,
                    detail: shared(&r.detail),
                    action_label: shared(&r.action_label),
                })
                .collect();
            let content_h = ui_rows.len() as f32 * 58.0;
            data.set_s_rows(ModelRc::new(VecModel::from(ui_rows)));
            data.set_s_adjusting(nav.adjusting);
            data.set_s_scroll(apps::scroll_for(nav.focus as f32 * 58.0, 54.0, content_h, 372.0));
            // Bluetooth sheet: item 0 is the on/off switch, then up to 5 devices around the focus.
            let bt = &st.bluetooth;
            data.set_s_bt_open(nav.bt_open);
            data.set_s_bt_powered(bt.powered);
            data.set_s_bt_scanning(bt.scanning);
            data.set_s_bt_error(shared(bt.error.as_deref().unwrap_or("")));
            let passkey = st.onboarding.as_ref().and_then(|o| o.passkey);
            data.set_s_bt_passkey(shared(passkey.map(format_passkey).unwrap_or_default()));
            let start = (nav.bt_focus - 5).max(0) as usize;
            let items: Vec<UiBtDevice> = bt
                .devices
                .iter()
                .enumerate()
                .skip(start)
                .take(5)
                .map(|(i, d)| UiBtDevice {
                    name: shared(&d.name),
                    status: shared(apps::bt_device_status(d, bt.pairing_with.as_deref())),
                    icon: shared(if d.is_phone { "phone" } else { "bluetooth" }),
                    connected: d.connected,
                    item: i as i32 + 1,
                })
                .collect();
            data.set_s_bt_devices(ModelRc::new(VecModel::from(items)));
            data.set_s_bt_focus(nav.bt_focus);
            match &st.spotify.link_url {
                Some(url) => {
                    data.set_s_qr_visible(true);
                    if let Some(img) = qr_cached(&LINK_QR, url) {
                        data.set_s_qr(img);
                    }
                    data.set_s_qr_title(shared("Connect Spotify"));
                    data.set_s_qr_url(shared(url));
                    data.set_s_qr_hint(shared(
                        "Scan with your phone's camera (it must be tethered to the Car Thing) and log in. Press Back to cancel.",
                    ));
                }
                None => data.set_s_qr_visible(false),
            }
        }
        apps::Screen::Assistant => {
            data.set_a_phase(apps::voice_phase_id(st.voice.phase));
            data.set_a_level(st.voice.level);
            data.set_a_message(shared(st.voice.message.as_deref().unwrap_or("")));
            data.set_a_phone(shared(st.onboarding.as_ref().and_then(|o| o.phone_name.as_deref()).unwrap_or("")));
        }
    }
}

/// Top bar network indicator: (icon id, label, link is up).
fn network_badge(link: NetworkLink) -> (&'static str, &'static str, bool) {
    match link {
        NetworkLink::BtPan => ("globe", "Online via phone", true),
        NetworkLink::Wifi => ("wifi", "Online via Wi-Fi", true),
        NetworkLink::Other => ("globe", "Online", true),
        NetworkLink::Usb => ("usb", "USB link", true),
        NetworkLink::Offline => ("globe", "Offline", false),
    }
}

fn to_ui_prim(p: Prim, art: &Option<slint::Image>) -> UiPrim {
    let is_art = p.kind == PrimKind::Artwork;
    UiPrim {
        kind: prim_kind_id(p.kind),
        x: p.x,
        y: p.y,
        w: p.w,
        h: p.h,
        text: SharedString::from(p.text),
        icon: SharedString::from(p.icon),
        color_id: color_id(p.color),
        font_size: tree_layout::font_size(p.style),
        font_weight: tree_layout::font_weight(p.style),
        is_mono: matches!(p.style, WidgetTextStyle::Mono),
        value: p.value,
        active: p.active,
        action: SharedString::from(p.action),
        has_image: is_art && art.is_some(),
        image: if is_art { art.clone().unwrap_or_default() } else { slint::Image::default() },
    }
}

fn sync_ui(ui: &SuperbirdShell, st: &HomescreenState) {
    let time_str = ui.get_clock_text();
    let date_line = clock::date_line(&clock::now_local(), st.next_event.as_ref());
    let date_str = date_line.as_str();
    let art = artwork_image(st.media.artwork_file.as_deref());

    let ui_widgets: Vec<UiWidget> = st
        .page_widgets()
        .into_iter()
        .map(|w| {
            let tree = st.render_tree(w, time_str.as_str(), date_str);
            let (cw, ch) = grid::content_px(w.size);
            let prims: Vec<UiPrim> = tree_layout::layout(&tree, cw, ch)
                .into_iter()
                .map(|p| to_ui_prim(p, &art))
                .collect();

            UiWidget {
                instance_id: SharedString::from(w.instance_id.as_str()),
                title: SharedString::from(st.widget_title(w)),
                col: w.col as i32,
                row: w.row as i32,
                cols: w.size.cols() as i32,
                rows: w.size.rows() as i32,
                size_label: SharedString::from(w.size.label()),
                can_resize: st.can_resize(&w.instance_id),
                is_quickjs: w.is_quickjs(),
                prims: ModelRc::new(VecModel::from(prims)),
            }
        })
        .collect();
    ui.set_widgets(ModelRc::new(VecModel::from(ui_widgets)));

    let ui_catalog: Vec<UiCatalogItem> = st
        .catalog()
        .into_iter()
        .map(|c| UiCatalogItem {
            catalog_id: SharedString::from(c.catalog_id),
            app_name: SharedString::from(c.app_name),
            title: SharedString::from(c.title),
            size_label: SharedString::from(c.default_size.label()),
            is_quickjs: c.is_quickjs,
            fits: c.fits,
        })
        .collect();
    ui.set_catalog_items(ModelRc::new(VecModel::from(ui_catalog)));

    let ui_slots: Vec<UiMoveSlot> = st
        .moving_instance_id
        .as_deref()
        .map(|id| {
            st.valid_move_slots(id)
                .into_iter()
                .map(|s| UiMoveSlot {
                    col: s.col as i32,
                    row: s.row as i32,
                    cols: s.cols as i32,
                    rows: s.rows as i32,
                    is_current: s.is_current,
                })
                .collect()
        })
        .unwrap_or_default();
    ui.set_move_slots(ModelRc::new(VecModel::from(ui_slots)));

    let ui_dock: Vec<UiDockItem> = dock::dock_slots(&st.apps, st.active_app_id, st.app_frozen)
        .into_iter()
        .map(|d| UiDockItem {
            name: SharedString::from(d.name),
            icon: SharedString::from(d.icon),
            bg: slint::Color::from_argb_encoded(d.bg),
            fg: slint::Color::from_argb_encoded(d.fg),
            installed: d.app_id.is_some(),
            frozen: d.frozen,
            running: d.running,
        })
        .collect();
    ui.set_dock_items(ModelRc::new(VecModel::from(ui_dock)));

    let ui_library: Vec<UiAppTile> = dock::library_tiles(&st.apps, st.active_app_id, st.app_frozen)
        .into_iter()
        .map(|t| UiAppTile {
            name: SharedString::from(t.name),
            icon: SharedString::from(t.icon),
            letter: SharedString::from(t.letter),
            bg: slint::Color::from_argb_encoded(t.bg),
            fg: slint::Color::from_argb_encoded(t.fg),
            frozen: t.frozen,
            running: t.running,
        })
        .collect();
    ui.set_library_items(ModelRc::new(VecModel::from(ui_library)));

    ui.set_volume_pct(st.media.volume_pct as i32);
    ui.set_free_ram_enabled(st.active_app_id.is_some());
    ui.set_ram_used_mb(st.ram_used_mb as i32);
    ui.set_ram_total_mb(st.ram_total_mb as i32);
    ui.set_ram_daemon_mb(st.ram_daemon_mb as i32);
    ui.set_ram_shell_mb(st.ram_shell_mb as i32);
    ui.set_ram_app_mb(st.ram_app_mb as i32);

    let (net_icon, net_label, net_up) = network_badge(st.network);
    ui.set_network_icon(SharedString::from(net_icon));
    ui.set_network_label(SharedString::from(net_label));
    ui.set_network_up(net_up);
    ui.set_bluetooth_on(st.bluetooth_connected);
    sync_onboarding(ui, st);
    ui.set_voice_phase(match st.voice.phase {
        VoicePhase::Idle => 0,
        VoicePhase::Connecting => 1,
        VoicePhase::Listening => 2,
        VoicePhase::Error => 3,
    });
    ui.set_voice_level(st.voice.level);
    ui.set_voice_message(SharedString::from(st.voice.message.as_deref().unwrap_or("")));

    sync_apps(ui, st);

    ui.set_edit_mode(st.edit_mode);
    ui.set_picker_open(st.picker_open);
    ui.set_active_page(st.active_page as i32);
    ui.set_moving_instance_id(SharedString::from(
        st.moving_instance_id.as_deref().unwrap_or(""),
    ));
    ui.set_brightness_pct(st.brightness_pct as i32);
    ui.set_standby_track(SharedString::from(st.media.track_title.as_str()));
    ui.set_standby_artist(SharedString::from(st.media.artist.as_str()));
    ui.set_standby_playing(st.media.is_playing);
    ui.set_ram_text(SharedString::from(format!(
        "{} / {} MB · Slot {}",
        st.ram_used_mb, st.ram_total_mb, st.active_slot
    )));
}

fn register_quickjs_widgets(st: &HomescreenState, ipc_tx: &UnboundedSender<ShellCommand>) {
    for w in &st.widgets {
        if let WidgetSource::QuickJs { app_id, widget_id } = &w.source {
            let _ = ipc_tx.send(ShellCommand::AddWidget {
                instance_id: w.instance_id.clone(),
                app_id: *app_id,
                widget_id: widget_id.clone(),
                size: w.size,
            });
        }
    }
}

fn dispatch_action(
    ui: &SuperbirdShell,
    st: &mut HomescreenState,
    ipc_tx: &UnboundedSender<ShellCommand>,
    instance_id: &str,
    action: &str,
) {
    match action {
        "media.toggle_play" => {
            st.media.is_playing = !st.media.is_playing;
            let _ = ipc_tx.send(ShellCommand::MediaTogglePlay);
            sync_ui(ui, st);
        }
        "media.next" => {
            let _ = ipc_tx.send(ShellCommand::MediaNext);
            ui.set_toast_text(SharedString::from("Next track"));
        }
        "media.prev" => {
            let _ = ipc_tx.send(ShellCommand::MediaPrev);
            ui.set_toast_text(SharedString::from("Previous track"));
        }
        _ => {
            info!(%instance_id, %action, "Dispatching QuickJS widget action");
            let _ = ipc_tx.send(ShellCommand::WidgetAction {
                instance_id: instance_id.to_string(),
                action: action.to_string(),
            });
            ui.set_toast_text(SharedString::from(format!("Action: {action}")));
        }
    }
}

/// Carries out what an app screen asked for (see `apps::Effect`), then refreshes the UI.
/// Never called with `state` borrowed: several effects run UI callbacks that borrow it.
fn apply_app_effect(
    ui: &SuperbirdShell,
    state: &Rc<RefCell<HomescreenState>>,
    ipc_tx: &UnboundedSender<ShellCommand>,
    volume_scrub: &Rc<RefCell<bool>>,
    effect: apps::Effect,
) {
    use apps::Effect;
    match effect {
        Effect::None => {}
        Effect::Send(cmd) => {
            let _ = ipc_tx.send(cmd);
        }
        Effect::Volume(delta) => {
            ui.invoke_adjust_volume(delta);
            // On Now Playing the dial stays on volume, so its click keeps meaning play/pause.
            *volume_scrub.borrow_mut() = false;
        }
        Effect::SetVolume(pct) => {
            let pct = pct.clamp(0, 100) as u8;
            state.borrow_mut().media.volume_pct = pct;
            let _ = ipc_tx.send(ShellCommand::SetVolume { pct });
        }
        Effect::SetBrightness(pct) => ui.invoke_set_brightness(pct),
        Effect::Toast(message) => ui.set_toast_text(SharedString::from(message)),
        Effect::NextWallpaper => ui.invoke_next_wallpaper(),
        Effect::FreeRam => ui.invoke_free_ram(),
        Effect::ConfirmSetup => ui.set_setup_confirm_visible(true),
        Effect::VoiceToggle => ui.invoke_voice_toggle(),
        Effect::Open(screen) => state.borrow_mut().nav.open(screen),
    }
    sync_ui(ui, &state.borrow());
}

/// Opens a native app screen over the home screen (closing other overlays).
fn open_screen(
    ui_weak: &slint::Weak<SuperbirdShell>,
    state: &Rc<RefCell<HomescreenState>>,
    ipc_tx: &UnboundedSender<ShellCommand>,
    screen: apps::Screen,
) {
    let Some(ui) = ui_weak.upgrade() else { return };
    ui.set_cc_open(false);
    ui.set_library_open(false);
    ui.set_standby_open(false);
    {
        let mut st = state.borrow_mut();
        st.edit_mode = false;
        st.picker_open = false;
        st.moving_instance_id = None;
        st.nav.open(screen);
        if screen == apps::Screen::Weather || screen == apps::Screen::Calendar {
            // Fresh data when the screen opens (the daemon rate-limits nothing here: it is
            // a single fetch, and it is skipped while offline).
            if st.weather.is_none() || screen == apps::Screen::Calendar {
                let _ = ipc_tx.send(ShellCommand::RefreshToday);
            }
        }
    }
    sync_ui(&ui, &state.borrow());
}

/// Whether desktop keyboard shortcuts simulate the hardware controls.
/// On by default for host dev; the device unit sets `SUPERBIRD_DEV_KEYS=0`.
fn dev_keys_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().init();

    let state_path = std::env::var("SUPERBIRD_STATE_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./data/homescreen.json"));
    let daemon_addr =
        std::env::var("SUPERBIRD_ADDR").unwrap_or_else(|_| "127.0.0.1:8891".into());
    // superbirdd's admin token: SUPERBIRD_ADMIN_TOKEN, else the daemon's token file, which
    // sits next to the homescreen state file (/var/lib/thingos on device, ./data in host dev).
    let admin_token = ipc::TokenSource {
        value: std::env::var("SUPERBIRD_ADMIN_TOKEN").ok(),
        file: std::env::var("SUPERBIRD_ADMIN_TOKEN_FILE")
            .map(PathBuf::from)
            .ok()
            .or_else(|| state_path.parent().map(|d| d.join("admin-token"))),
    };

    let ui = SuperbirdShell::new()?;

    // Wallpapers: built-ins plus photos from SUPERBIRD_WALLPAPER_DIR, defaulting to a
    // `wallpapers/` folder next to the homescreen state file (/var/lib/thingos on device).
    let wallpaper_dir = std::env::var("SUPERBIRD_WALLPAPER_DIR")
        .map(PathBuf::from)
        .ok()
        .or_else(|| state_path.parent().map(|d| d.join("wallpapers")));
    let wallpapers = Rc::new(RefCell::new(WallpaperCtl::new(wallpaper_dir)));
    let first = std::env::var("SUPERBIRD_WALLPAPER")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    wallpapers.borrow_mut().show(&ui, first, false);
    ui.set_dev_keys(dev_keys_enabled(std::env::var("SUPERBIRD_DEV_KEYS").ok().as_deref()));
    let state = Rc::new(RefCell::new(HomescreenState::new(Some(state_path))));

    // Start on the saved wallpaper choice, else SUPERBIRD_WALLPAPER (index), else the first.
    {
        let saved = state.borrow().wallpaper.clone();
        let mut ctl = wallpapers.borrow_mut();
        let first = saved
            .and_then(|key| ctl.list.iter().position(|w| w.key() == key))
            .or_else(|| std::env::var("SUPERBIRD_WALLPAPER").ok().and_then(|v| v.parse().ok()))
            .unwrap_or(0);
        ctl.show(&ui, first, false);
    }

    // Initial render before IPC connects
    sync_ui(&ui, &state.borrow());

    let ui_weak_ipc = ui.as_weak();
    let ipc_tx_holder: Rc<RefCell<Option<UnboundedSender<ShellCommand>>>> =
        Rc::new(RefCell::new(None));

    // Use a channel-backed Slint callback trampoline so the IPC thread never touches Rc<RefCell<..>>.
    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<IpcNotice>();
    let ev_rx = Rc::new(RefCell::new(ev_rx));

    let ipc_tx = ipc::spawn_ipc_client(daemon_addr, admin_token, {
        let ui_weak = ui_weak_ipc.clone();
        move |notice| {
            let _ = ev_tx.send(notice);
            let _ = ui_weak.upgrade_in_event_loop(|_| {});
        }
    });
    *ipc_tx_holder.borrow_mut() = Some(ipc_tx.clone());

    // Poll IPC notices on the Slint event loop cleanly via a fast Slint timer (33ms = 30Hz check).
    let ipc_timer = slint::Timer::default();
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let ev_rx = ev_rx.clone();
        ipc_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(33),
            move || {
                let Some(ui) = ui_weak.upgrade() else {
                    return;
                };
                let mut changed = false;
                while let Ok(notice) = ev_rx.borrow().try_recv() {
                    match notice {
                        IpcNotice::Connected => {
                            ui.set_daemon_connected(true);
                            register_quickjs_widgets(&state.borrow(), &ipc_tx);
                            changed = true;
                        }
                        IpcNotice::Disconnected => {
                            ui.set_daemon_connected(false);
                        }
                        IpcNotice::Event(ev) => {
                            let mut st = state.borrow_mut();
                            match ev {
                                DaemonEvent::MediaUpdated(media) => {
                                    st.media = media;
                                    st.media_at = Some(std::time::Instant::now());
                                    changed = true;
                                }
                                DaemonEvent::SpotifyUpdated(link) => {
                                    st.spotify = link;
                                    changed = true;
                                }
                                DaemonEvent::BluetoothUpdated(bt) => {
                                    st.nav.bt_focus = st.nav.bt_focus.min(bt.devices.len() as i32);
                                    st.bluetooth = bt;
                                    changed = true;
                                }
                                DaemonEvent::SpotifyDevices { devices } => {
                                    st.nav.devices_loading = false;
                                    st.nav.device_focus = devices.iter().position(|d| d.is_active).unwrap_or(0) as i32;
                                    st.spotify_devices = devices;
                                    changed = true;
                                }
                                DaemonEvent::SystemStatus(sys) => {
                                    st.brightness_pct = sys.brightness_pct;
                                    st.ram_used_mb = sys.ram_used_mb;
                                    st.ram_total_mb = sys.ram_total_mb;
                                    st.ram_daemon_mb = sys.ram_daemon_mb;
                                    st.ram_shell_mb = sys.ram_shell_mb;
                                    st.ram_app_mb = sys.ram_app_mb;
                                    st.active_slot = sys.active_slot;
                                    st.network = sys.network;
                                    st.display_on = sys.display_on;
                                    st.bluetooth_connected = sys.bluetooth_connected;
                                    st.active_app_id = sys.active_app_id;
                                    st.app_frozen = sys.app_frozen;
                                    st.os_version = sys.os_version;
                                    // A web app came to the front: the native screen steps aside.
                                    if st.active_app_id.is_some() && !st.app_frozen {
                                        st.nav.close();
                                    }
                                    changed = true;
                                }
                                DaemonEvent::WeatherUpdated { weather, note } => {
                                    st.weather = weather;
                                    st.weather_note = note;
                                    changed = true;
                                }
                                DaemonEvent::OnboardingUpdated(o) => {
                                    let finished = o.step == OnboardingStep::Done
                                        && st.onboarding.as_ref().is_some_and(|prev| prev.step != OnboardingStep::Done);
                                    st.onboarding = Some(o);
                                    if finished {
                                        ui.set_toast_text(SharedString::from("Setup complete. Welcome to ThingOS"));
                                    }
                                    changed = true;
                                }
                                DaemonEvent::VoiceUpdated(v) => {
                                    st.voice = v;
                                    changed = true;
                                }
                                DaemonEvent::SetupRestartRequested => {
                                    ui.set_cc_open(false);
                                    ui.set_library_open(false);
                                    ui.set_standby_open(false);
                                    ui.set_setup_confirm_visible(true);
                                }
                                DaemonEvent::AgendaUpdated { next, upcoming, note } => {
                                    st.next_event = next;
                                    st.upcoming = upcoming;
                                    st.agenda_note = note;
                                    let max = (st.upcoming.len() as i32 - 1).max(0);
                                    if st.nav.screen == Some(apps::Screen::Calendar) && st.nav.focus > max {
                                        st.nav.focus = max;
                                    }
                                    changed = true;
                                }
                                DaemonEvent::WidgetUpdated(snap) => {
                                    st.apply_snapshot(snap);
                                    changed = true;
                                }
                                DaemonEvent::AppsChanged { apps } => {
                                    st.apply_apps(apps);
                                    changed = true;
                                }
                                // Followed by AppsChanged + Toast from the daemon; nothing extra to do.
                                DaemonEvent::AppInstalled { .. }
                                | DaemonEvent::AppUninstalled { .. }
                                | DaemonEvent::CastUpdated(_)
                                | DaemonEvent::CastCommand { .. } => {}
                                DaemonEvent::Toast { message } => {
                                    ui.set_toast_text(SharedString::from(message));
                                }
                                DaemonEvent::Input(input) => {
                                    drop(st);
                                    // A voice session takes the dial click / Back as "stop".
                                    let voice_busy = matches!(
                                        state.borrow().voice.phase,
                                        VoicePhase::Connecting | VoicePhase::Listening
                                    );
                                    if voice_busy {
                                        if matches!(
                                            input,
                                            InputEvent::Button { button: HardwareButton::DialClick | HardwareButton::Back, .. }
                                        ) {
                                            let _ = ipc_tx.send(ShellCommand::VoiceStop);
                                            continue;
                                        }
                                    }
                                    // The "set up again?" dialog takes the dial click / Back.
                                    if ui.get_setup_confirm_visible() {
                                        match input {
                                            InputEvent::Button { button: HardwareButton::DialClick, kind: PressKind::Short } => {
                                                ui.invoke_setup_confirm_answer(true);
                                            }
                                            InputEvent::Button { button: HardwareButton::Back, kind: PressKind::Short } => {
                                                ui.invoke_setup_confirm_answer(false);
                                            }
                                            _ => {}
                                        }
                                        continue;
                                    }
                                    // During first-boot setup the dial click / Back answer a
                                    // pairing request; everything else waits until setup ends.
                                    if ui.get_onboarding_visible() {
                                        let pairing = !ui.get_onboarding_passkey().is_empty();
                                        // Picking a phone from the scan (pairing step, nothing pending).
                                        let picking = !pairing
                                            && ui.get_onboarding_step() == 0
                                            && ui.get_onboarding_pairing_with().is_empty()
                                            && ui.get_onboarding_nearby().row_count() > 0;
                                        match input {
                                            InputEvent::DialRotate { delta } if picking => {
                                                let last = ui.get_onboarding_nearby().row_count() as i32 - 1;
                                                let next = (ui.get_onboarding_nearby_focus() + delta.signum()).clamp(0, last);
                                                ui.set_onboarding_nearby_focus(next);
                                            }
                                            InputEvent::Button { button: HardwareButton::DialClick, kind: PressKind::Short } if picking => {
                                                ui.invoke_onboarding_pair(ui.get_onboarding_nearby_focus());
                                            }
                                            // Phone paired without internet sharing: Back forgets it to pair again.
                                            InputEvent::Button { button: HardwareButton::Back, kind: PressKind::Short }
                                                if !pairing && ui.get_onboarding_step() == 1 && !ui.get_onboarding_can_tether() =>
                                            {
                                                let address = state.borrow().onboarding.as_ref().and_then(|o| o.phone_address.clone());
                                                if let Some(address) = address {
                                                    let _ = ipc_tx.send(ShellCommand::BluetoothForget { address });
                                                }
                                            }
                                            InputEvent::Button { button: HardwareButton::DialClick, kind: PressKind::Short }
                                                if !pairing && ui.get_onboarding_step() == 2 && !ui.get_onboarding_suggest_place().is_empty() =>
                                            {
                                                ui.invoke_onboarding_accept_suggestion();
                                            }
                                            InputEvent::Button { button: HardwareButton::DialClick, kind: PressKind::Short } if pairing => {
                                                let _ = ipc_tx.send(ShellCommand::ConfirmPairing { accept: true });
                                            }
                                            InputEvent::Button { button: HardwareButton::Back, kind: PressKind::Short } if pairing => {
                                                let _ = ipc_tx.send(ShellCommand::ConfirmPairing { accept: false });
                                            }
                                            _ => {}
                                        }
                                        continue;
                                    }
                                    match input {
                                        InputEvent::DialRotate { delta } => ui.invoke_dial_spin(delta),
                                        InputEvent::Button {
                                            button: HardwareButton::Top1,
                                            kind: PressKind::Short,
                                        } => {
                                            let edit_target = {
                                                let st = state.borrow();
                                                st.edit_mode.then(|| {
                                                    st.widgets
                                                        .get(st.focused_widget_idx)
                                                        .map(|w| w.instance_id.clone())
                                                }).flatten()
                                            };
                                            if let Some(id) = edit_target {
                                                ui.invoke_remove_widget(SharedString::from(id));
                                            } else {
                                                ui.invoke_launch_dock_app(0);
                                            }
                                        }
                                        InputEvent::Button {
                                            button: HardwareButton::Top2,
                                            kind: PressKind::Short,
                                        } => {
                                            if state.borrow().edit_mode {
                                                ui.invoke_open_picker();
                                            } else {
                                                ui.invoke_launch_dock_app(1);
                                            }
                                        }
                                        InputEvent::Button {
                                            button: HardwareButton::Top3,
                                            kind: PressKind::Short,
                                        } => {
                                            let edit_target = {
                                                let st = state.borrow();
                                                st.edit_mode.then(|| {
                                                    st.widgets
                                                        .get(st.focused_widget_idx)
                                                        .map(|w| w.instance_id.clone())
                                                }).flatten()
                                            };
                                            if let Some(id) = edit_target {
                                                ui.invoke_resize_widget(SharedString::from(id));
                                            } else {
                                                ui.invoke_launch_dock_app(2);
                                            }
                                        }
                                        InputEvent::Button {
                                            button: HardwareButton::Top4,
                                            kind: PressKind::Short,
                                        } => ui.invoke_launch_dock_app(3),
                                        InputEvent::Button {
                                            button: HardwareButton::DialClick,
                                            kind: PressKind::Short,
                                        } => ui.invoke_dial_click(),
                                        InputEvent::Button {
                                            button: HardwareButton::DialClick,
                                            kind: PressKind::Double,
                                        } => {
                                            ui.invoke_adjust_volume(0);
                                        }
                                        InputEvent::Button {
                                            button: HardwareButton::Back,
                                            kind: PressKind::Short,
                                        } => ui.invoke_back_pressed(),
                                        InputEvent::Button {
                                            button: HardwareButton::Top5,
                                            kind: PressKind::Short,
                                        } => ui.invoke_toggle_cc(),
                                        // Long-press the dial: talk to the phone's assistant.
                                        InputEvent::Button {
                                            button: HardwareButton::DialClick,
                                            kind: PressKind::Long,
                                        } => ui.invoke_voice_toggle(),
                                        InputEvent::Button {
                                            button: HardwareButton::Top4,
                                            kind: PressKind::Long,
                                        } => ui.invoke_toggle_edit_mode(),
                                        InputEvent::EmergencyHome => {
                                            let mut st = state.borrow_mut();
                                            st.edit_mode = false;
                                            st.picker_open = false;
                                            st.moving_instance_id = None;
                                            ui.set_cc_open(false);
                                            ui.set_library_open(false);
                                            changed = true;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
                if changed {
                    sync_ui(&ui, &state.borrow());
                }
            },
        );
    }

    // Shared UX state: floating HUD timer, StandBy inactivity counter, and Volume Scrub mode.
    let hud_ticks = Rc::new(RefCell::new(0u8));
    let idle_ticks = Rc::new(RefCell::new(0u32));
    let volume_scrub = Rc::new(RefCell::new(false));
    let standby_after_ticks: u32 = std::env::var("SUPERBIRD_STANDBY_SECS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(45)
        .saturating_mul(5); // 200ms per tick

    // Control Center toggle + Brightness, Volume HUD, Page, StandBy & Sleep callbacks
    {
        let ui_weak = ui.as_weak();
        let idle_ticks = idle_ticks.clone();
        ui.on_toggle_cc(move || {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                let open = !ui.get_cc_open();
                ui.set_cc_open(open);
                if open {
                    ui.set_cc_focus(0);
                    ui.set_cc_adjusting(false);
                    ui.set_library_open(false);
                }
            }
        });
    }

    // App Library drawer
    {
        let ui_weak = ui.as_weak();
        let idle_ticks = idle_ticks.clone();
        ui.on_open_library(move || {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_cc_open(false);
                ui.set_library_focus_index(0);
                ui.set_library_open(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_library(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_library_open(false);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_launch_library_app(move |idx| {
            let tiles = {
                let st = state.borrow();
                dock::library_tiles(&st.apps, st.active_app_id, st.app_frozen)
            };
            if let Some(tile) = tiles.get(idx.max(0) as usize) {
                if let Some(screen) = apps::Screen::for_app(tile.app_id) {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_library_open(false);
                    }
                    open_screen(&ui_weak, &state, &ipc_tx, screen);
                    return;
                }
                state.borrow_mut().nav.close();
                info!(app_id = %tile.app_id, "Launching app from App Library");
                let _ = ipc_tx.send(ShellCommand::LaunchApp { app_id: tile.app_id });
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_library_open(false);
                }
            }
        });
    }

    // Control Center actions (row index = cc_focus): 0 brightness, 1 volume (toggle dial
    // adjust mode), 2 edit home, 3 free RAM, 4 StandBy, 5 sleep.
    {
        let ui_weak = ui.as_weak();
        ui.on_cc_activate(move |row| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_cc_focus(row);
            match row {
                0 | 1 => ui.set_cc_adjusting(!ui.get_cc_adjusting()),
                2 => {
                    ui.set_cc_open(false);
                    ui.invoke_toggle_edit_mode();
                }
                3 => ui.invoke_free_ram(),
                4 => ui.invoke_next_wallpaper(),
                5 => ui.invoke_open_library(),
                6 => {
                    ui.set_cc_open(false);
                    ui.invoke_toggle_standby();
                }
                7 => {
                    ui.set_cc_open(false);
                    ui.invoke_sleep_display();
                }
                _ => {}
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_free_ram(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some(app_id) = st.active_app_id else {
                ui.set_toast_text(SharedString::from("No background app to close"));
                return;
            };
            let name = st
                .apps
                .iter()
                .find(|a| a.id == app_id)
                .map_or_else(|| "app".to_string(), |a| a.name.clone());
            let _ = ipc_tx.send(ShellCommand::EvictActiveApp);
            ui.set_toast_text(SharedString::from(format!("Closed {name} · RAM freed")));
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let hud_ticks = hud_ticks.clone();
        let idle_ticks = idle_ticks.clone();
        ui.on_set_brightness(move |pct| {
            *idle_ticks.borrow_mut() = 0;
            let clamped = pct.clamp(10, 100) as u8;
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow_mut().brightness_pct = clamped;
                ui.set_brightness_pct(clamped as i32);
                ui.set_hud_icon(SharedString::from("sun"));
                ui.set_hud_label(SharedString::from("Brightness"));
                ui.set_hud_pct(clamped as i32);
                ui.set_hud_visible(true);
                *hud_ticks.borrow_mut() = 8;
                let _ = ipc_tx.send(ShellCommand::SetBrightness { pct: clamped });
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let hud_ticks = hud_ticks.clone();
        let idle_ticks = idle_ticks.clone();
        let volume_scrub = volume_scrub.clone();
        ui.on_adjust_volume(move |delta| {
            *idle_ticks.borrow_mut() = 0;
            *volume_scrub.borrow_mut() = true;
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let next = (st.media.volume_pct as i32 + delta).clamp(0, 100) as u8;
                st.media.volume_pct = next;
                ui.set_hud_icon(SharedString::from(if next == 0 { "volume-off" } else { "volume" }));
                ui.set_hud_label(SharedString::from("Volume"));
                ui.set_hud_pct(next as i32);
                ui.set_hud_visible(true);
                *hud_ticks.borrow_mut() = 8;
                let _ = ipc_tx.send(ShellCommand::SetVolume { pct: next });
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let idle_ticks = idle_ticks.clone();
        ui.on_set_page(move |page| {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.set_page(page.max(0) as u8);
                ui.set_focused_index(0);
                sync_ui(&ui, &st);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let idle_ticks = idle_ticks.clone();
        ui.on_toggle_standby(move || {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_standby_open(!ui.get_standby_open());
            }
        });
    }
    {
        let ipc_tx = ipc_tx.clone();
        ui.on_sleep_display(move || {
            let _ = ipc_tx.send(ShellCommand::SleepDisplay);
        });
    }

    // 200ms UX housekeeping timer: auto-dismiss toast (2.6s), auto-hide HUD (1.6s), and
    // enter StandBy Night Clock after inactivity.
    // Wallpaper: manual change (W key / Control Center) and auto-rotation
    {
        let ui_weak = ui.as_weak();
        let wallpapers = wallpapers.clone();
        let state = state.clone();
        ui.on_next_wallpaper(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut ctl = wallpapers.borrow_mut();
            if let Some(name) = ctl.next(&ui) {
                ui.set_toast_text(SharedString::from(format!("Wallpaper: {name}")));
                // Remember manual choices (auto-rotation doesn't write, to spare the flash).
                let mut st = state.borrow_mut();
                st.wallpaper = ctl.list.get(ctl.index).map(|w| w.key());
                st.save();
            }
        });
    }
    // Rotates every SUPERBIRD_WALLPAPER_SECS (default 120, 0 = off). Paused while an app
    // is in the foreground or StandBy is showing, so it never costs anything off-screen.
    let wallpaper_timer = slint::Timer::default();
    let rotate_secs: u64 = std::env::var("SUPERBIRD_WALLPAPER_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    if rotate_secs > 0 {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let wallpapers = wallpapers.clone();
        wallpaper_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(rotate_secs),
            move || {
                let Some(ui) = ui_weak.upgrade() else { return };
                let st = state.borrow();
                let app_in_front = st.active_app_id.is_some() && !st.app_frozen;
                if app_in_front || ui.get_standby_open() {
                    return;
                }
                drop(st);
                wallpapers.borrow_mut().next(&ui);
            },
        );
    }

    // Clock: local time, refreshed every second; widgets re-render when the minute changes.
    let h24 = clock::use_24h();
    ui.set_clock_text(SharedString::from(clock::time_text(&clock::now_local(), h24)));
    let clock_timer = slint::Timer::default();
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        clock_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let text = clock::time_text(&clock::now_local(), h24);
            if ui.get_clock_text() != text.as_str() {
                ui.set_clock_text(SharedString::from(text));
                sync_ui(&ui, &state.borrow());
            } else {
                // Keep the Now Playing progress bar moving between media reports.
                let st = state.borrow();
                if st.nav.screen == Some(apps::Screen::NowPlaying) && st.media.is_playing {
                    sync_apps(&ui, &st);
                }
            }
        });
    }

    let toast_timer = slint::Timer::default();
    let last_toast = Rc::new(RefCell::new(String::new()));
    let toast_ticks = Rc::new(RefCell::new(0u8));
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let last_toast = last_toast.clone();
        let toast_ticks = toast_ticks.clone();
        let hud_ticks = hud_ticks.clone();
        let idle_ticks = idle_ticks.clone();
        let volume_scrub = volume_scrub.clone();
        toast_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(200),
            move || {
                let Some(ui) = ui_weak.upgrade() else { return };

                // Toast auto-dismiss
                let cur = ui.get_toast_text().to_string();
                if cur.is_empty() {
                    *last_toast.borrow_mut() = String::new();
                    *toast_ticks.borrow_mut() = 0;
                } else if *last_toast.borrow() != cur {
                    *last_toast.borrow_mut() = cur;
                    *toast_ticks.borrow_mut() = 0;
                } else {
                    let mut ticks = toast_ticks.borrow_mut();
                    *ticks += 1;
                    if *ticks >= 13 {
                        ui.set_toast_text(SharedString::from(""));
                        *last_toast.borrow_mut() = String::new();
                        *ticks = 0;
                    }
                }

                // Floating Volume/Brightness HUD auto-hide
                let mut ht = hud_ticks.borrow_mut();
                if *ht > 0 {
                    *ht -= 1;
                    if *ht == 0 {
                        ui.set_hud_visible(false);
                        *volume_scrub.borrow_mut() = false;
                    }
                }

                // Ambient StandBy Night Clock idle trigger
                if standby_after_ticks > 0
                    && !ui.get_onboarding_visible()
                && !ui.get_setup_confirm_visible()
                && ui.get_voice_phase() == 0
                    && !ui.get_standby_open()
                    && !ui.get_cc_open()
                    && !state.borrow().edit_mode
                {
                    let mut it = idle_ticks.borrow_mut();
                    *it = it.saturating_add(1);
                    if *it >= standby_after_ticks {
                        ui.set_standby_open(true);
                    }
                }
            },
        );
    }

    // Toggle Edit Mode
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_toggle_edit_mode(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.edit_mode = !st.edit_mode;
                st.moving_instance_id = None;
                st.picker_open = false;
                ui.set_toast_text(SharedString::from(""));
                sync_ui(&ui, &st);
            }
        });
    }

    // Open / Close Add Widget Picker
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_open_picker(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.moving_instance_id = None;
                st.picker_open = true;
                sync_ui(&ui, &st);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_close_picker(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.picker_open = false;
                sync_ui(&ui, &st);
            }
        });
    }

    // Add widget from Edit Mode catalog
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_add_catalog_widget(move |catalog_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if let Some(placed) = st.add_from_catalog(catalog_id.as_str()) {
                    if let WidgetSource::QuickJs { app_id, widget_id } = &placed.source {
                        let _ = ipc_tx.send(ShellCommand::AddWidget {
                            instance_id: placed.instance_id.clone(),
                            app_id: *app_id,
                            widget_id: widget_id.clone(),
                            size: placed.size,
                        });
                    }
                    ui.set_toast_text(SharedString::from(format!(
                        "Added {} ({})",
                        st.widget_title(&placed),
                        placed.size.label()
                    )));
                    sync_ui(&ui, &st);
                } else {
                    ui.set_toast_text(SharedString::from("No space on 6×2 grid"));
                }
            }
        });
    }

    // Remove widget
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_remove_widget(move |instance_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if let Some(removed) = st.remove_widget(instance_id.as_str()) {
                    if removed.is_quickjs() {
                        let _ = ipc_tx.send(ShellCommand::RemoveWidget {
                            instance_id: removed.instance_id,
                        });
                    }
                    sync_ui(&ui, &st);
                }
            }
        });
    }

    // Start / Cancel / Confirm Move
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_start_move_widget(move |instance_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.picker_open = false;
                st.moving_instance_id = Some(instance_id.to_string());
                sync_ui(&ui, &st);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_cancel_move(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.moving_instance_id = None;
                sync_ui(&ui, &st);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_move_widget_to(move |col, row| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if let Some(id) = st.moving_instance_id.clone() {
                    if st.move_widget(&id, col as u8, row as u8) {
                        st.moving_instance_id = None;
                    }
                    sync_ui(&ui, &st);
                }
            }
        });
    }

    // Resize widget (cycles to next supported size that fits & notifies superbirdd)
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_resize_widget(move |instance_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if let Some(new_size) = st.cycle_resize(instance_id.as_str()) {
                    let is_qjs = st
                        .widgets
                        .iter()
                        .find(|w| w.instance_id == instance_id.as_str())
                        .is_some_and(|w| w.is_quickjs());
                    if is_qjs {
                        let _ = ipc_tx.send(ShellCommand::ResizeWidget {
                            instance_id: instance_id.to_string(),
                            size: new_size,
                        });
                    }
                    ui.set_toast_text(SharedString::from(format!(
                        "Resized to {}",
                        new_size.label()
                    )));
                    sync_ui(&ui, &st);
                }
            }
        });
    }

    // Widget interactive primitive action (Toggle / Button)
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_widget_action(move |instance_id, action| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                dispatch_action(&ui, &mut st, &ipc_tx, instance_id.as_str(), action.as_str());
            }
        });
    }

    // Card-level tap in Normal Mode
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_widget_clicked(move |instance_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if let Some(idx) = st
                    .widgets
                    .iter()
                    .position(|w| w.instance_id == instance_id.as_str())
                {
                    st.focused_widget_idx = idx;
                    ui.set_focused_index(idx as i32);
                    if let WidgetSource::Builtin { builtin } = st.widgets[idx].source {
                        if let Some(act) = builtin.primary_action() {
                            dispatch_action(&ui, &mut st, &ipc_tx, instance_id.as_str(), act);
                        }
                    }
                }
            }
        });
    }

    // Rotary Dial spin (context-aware across StandBy, Volume Scrub, Control Center, Picker, Move, Edit, and Multi-Page Normal Mode)
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let idle_ticks = idle_ticks.clone();
        let volume_scrub = volume_scrub.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_dial_spin(move |delta| {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_standby_open() {
                    ui.set_standby_open(false);
                    return;
                }
                if *volume_scrub.borrow() {
                    ui.invoke_adjust_volume(delta * 4);
                    return;
                }
                // 1. Control Center open -> move between rows, or scrub the slider being adjusted
                if ui.get_cc_open() {
                    if ui.get_cc_adjusting() {
                        if ui.get_cc_focus() == 0 {
                            let next = (ui.get_brightness_pct() + delta * 5).clamp(10, 100);
                            ui.invoke_set_brightness(next);
                        } else {
                            let mut st = state.borrow_mut();
                            let next = (st.media.volume_pct as i32 + delta * 4).clamp(0, 100) as u8;
                            st.media.volume_pct = next;
                            ui.set_volume_pct(next as i32);
                            let _ = ipc_tx.send(ShellCommand::SetVolume { pct: next });
                        }
                    } else {
                        ui.set_cc_focus((ui.get_cc_focus() + delta).rem_euclid(CC_ROWS));
                    }
                    return;
                }

                // A native app screen is open: the dial belongs to it.
                if state.borrow().nav.screen.is_some() {
                    let effect = {
                        let mut st = state.borrow_mut();
                        let counts = app_counts(&st);
                        let brightness = st.brightness_pct;
                        apps::on_dial(&mut st.nav, delta, brightness, counts)
                    };
                    apply_app_effect(&ui, &state, &ipc_tx, &volume_scrub, effect);
                    return;
                }

                let mut st = state.borrow_mut();

                // App Library open -> move through the app grid
                if ui.get_library_open() {
                    let count = dock::library_tiles(&st.apps, st.active_app_id, st.app_frozen).len() as i32;
                    if count > 0 {
                        ui.set_library_focus_index((ui.get_library_focus_index() + delta).rem_euclid(count));
                    }
                    return;
                }
                // 2. Add Widget Picker open -> scroll through catalog items
                if st.picker_open {
                    let count = st.catalog().len() as i32;
                    if count > 0 {
                        let next = (ui.get_picker_focus_index() + delta).rem_euclid(count);
                        ui.set_picker_focus_index(next);
                    }
                    return;
                }

                // 3. Edit Mode -> step moving widget across 6x2 grid OR focus widgets on active page
                if st.edit_mode {
                    if let Some(moving_id) = st.moving_instance_id.clone() {
                        if st.step_move_widget(&moving_id, delta) {
                            sync_ui(&ui, &st);
                        }
                        return;
                    }
                    let count = st.page_widgets().len() as i32;
                    if count > 0 {
                        let next = (ui.get_focused_index() + delta).rem_euclid(count);
                        ui.set_focused_index(next);
                        st.focused_widget_idx = next as usize;
                    }
                    return;
                }

                // 4. Normal Mode -> cycle focus across current page's widgets + dock;
                //    spinning past the end/start smoothly flips between Page 1 and Page 2!
                let page_count = st.page_widgets().len() as i32;
                let total = page_count + DOCK_SLOTS;
                if total > 0 {
                    let raw = ui.get_focused_index() + delta;
                    if raw >= total {
                        let next_page = (st.active_page + 1) % state::NUM_PAGES;
                        st.set_page(next_page);
                        ui.set_focused_index(0);
                        sync_ui(&ui, &st);
                    } else if raw < 0 {
                        let prev_page = (st.active_page + state::NUM_PAGES - 1) % state::NUM_PAGES;
                        st.set_page(prev_page);
                        let new_total = st.page_widgets().len() as i32 + DOCK_SLOTS;
                        ui.set_focused_index((new_total - 1).max(0));
                        sync_ui(&ui, &st);
                    } else {
                        ui.set_focused_index(raw);
                        if raw < page_count {
                            st.focused_widget_idx = raw as usize;
                        }
                    }
                }
            }
        });
    }

    // Rotary Dial click (context-aware across StandBy, Control Center, Picker, Edit Mode, and Normal Mode)
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let idle_ticks = idle_ticks.clone();
        let volume_scrub = volume_scrub.clone();
        ui.on_dial_click(move || {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_standby_open() {
                    ui.set_standby_open(false);
                    return;
                }
                if *volume_scrub.borrow() {
                    *volume_scrub.borrow_mut() = false;
                    ui.set_hud_visible(false);
                    return;
                }
                if ui.get_cc_open() {
                    ui.invoke_cc_activate(ui.get_cc_focus());
                    return;
                }
                if state.borrow().nav.screen.is_some() {
                    let effect = {
                        let mut st = state.borrow_mut();
                        let st = &mut *st;
                        // A pairing code is waiting in Settings → Bluetooth: the click accepts it.
                        if st.nav.bt_open && st.onboarding.as_ref().is_some_and(|o| o.passkey.is_some()) {
                            apps::Effect::Send(ShellCommand::ConfirmPairing { accept: true })
                        } else {
                            apps::on_click(&mut st.nav, &st.spotify, &st.spotify_devices, &st.bluetooth)
                        }
                    };
                    apply_app_effect(&ui, &state, &ipc_tx, &volume_scrub, effect);
                    return;
                }
                if ui.get_library_open() {
                    ui.invoke_launch_library_app(ui.get_library_focus_index());
                    return;
                }

                let mut st = state.borrow_mut();
                if st.picker_open {
                    let idx = ui.get_picker_focus_index().max(0) as usize;
                    if let Some(entry) = st.catalog().get(idx).cloned() {
                        drop(st);
                        ui.invoke_add_catalog_widget(SharedString::from(entry.catalog_id));
                    }
                    return;
                }

                if st.edit_mode {
                    if st.moving_instance_id.is_some() {
                        st.moving_instance_id = None;
                        sync_ui(&ui, &st);
                    } else if let Some(w) = st.page_widgets().get(st.focused_widget_idx).copied().cloned() {
                        st.moving_instance_id = Some(w.instance_id);
                        sync_ui(&ui, &st);
                    }
                    return;
                }
                let idx = ui.get_focused_index() as usize;
                let page_ws: Vec<state::PlacedWidget> =
                    st.page_widgets().into_iter().cloned().collect();
                if let Some(w) = page_ws.get(idx).cloned() {
                    if let WidgetSource::Builtin { builtin } = w.source {
                        if let Some(act) = builtin.primary_action() {
                            dispatch_action(&ui, &mut st, &ipc_tx, &w.instance_id, act);
                        }
                    } else {
                        // Trigger the first interactive action on a QuickJS widget when clicked via dial.
                        let tree = st.render_tree(&w, ui.get_clock_text().as_str(), "");
                        let (cw, ch) = grid::content_px(w.size);
                        if let Some(prim) = tree_layout::layout(&tree, cw, ch)
                            .into_iter()
                            .find(|p| !p.action.is_empty())
                        {
                            dispatch_action(&ui, &mut st, &ipc_tx, &w.instance_id, &prim.action);
                        }
                    }
                } else {
                    let dock_idx = (idx - page_ws.len()) as i32;
                    drop(st);
                    ui.invoke_launch_dock_app(dock_idx);
                }
            }
        });
    }

    // Back / Escape button
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let idle_ticks = idle_ticks.clone();
        let ipc_tx = ipc_tx.clone();
        let volume_scrub = volume_scrub.clone();
        ui.on_back_pressed(move || {
            *idle_ticks.borrow_mut() = 0;
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_standby_open() {
                    ui.set_standby_open(false);
                    return;
                }
                if ui.get_cc_open() {
                    if ui.get_cc_adjusting() {
                        ui.set_cc_adjusting(false);
                    } else {
                        ui.set_cc_open(false);
                    }
                    return;
                }
                if state.borrow().nav.screen.is_some() {
                    let effect = {
                        let mut st = state.borrow_mut();
                        let st = &mut *st;
                        if st.nav.bt_open && st.onboarding.as_ref().is_some_and(|o| o.passkey.is_some()) {
                            apps::Effect::Send(ShellCommand::ConfirmPairing { accept: false })
                        } else {
                            apps::on_back(&mut st.nav, &st.spotify)
                        }
                    };
                    apply_app_effect(&ui, &state, &ipc_tx, &volume_scrub, effect);
                    return;
                }
                if ui.get_library_open() {
                    ui.set_library_open(false);
                    return;
                }
                let mut st = state.borrow_mut();
                if st.picker_open {
                    st.picker_open = false;
                    sync_ui(&ui, &st);
                } else if st.moving_instance_id.is_some() {
                    st.moving_instance_id = None;
                    sync_ui(&ui, &st);
                } else if st.edit_mode {
                    st.edit_mode = false;
                    sync_ui(&ui, &st);
                } else {
                    // Back on the plain home screen opens the App Library (as in the prototype).
                    drop(st);
                    ui.invoke_open_library();
                }
            }
        });
    }

    // Dock app launcher: slots come from dock::dock_slots, the same list the dock renders.
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_launch_dock_app(move |idx| {
            let slots = {
                let st = state.borrow();
                dock::dock_slots(&st.apps, st.active_app_id, st.app_frozen)
            };
            let Some(slot) = slots.get(idx as usize) else { return };
            match slot.app_id {
                Some(app_id) if apps::Screen::for_app(app_id).is_some() => {
                    let screen = apps::Screen::for_app(app_id).expect("checked");
                    info!(dock_slot = idx, ?screen, "Opening native app screen");
                    open_screen(&ui_weak, &state, &ipc_tx, screen);
                }
                Some(app_id) => {
                    state.borrow_mut().nav.close();
                    info!(dock_slot = idx, %app_id, "Launching dock app via superbirdd IPC");
                    let _ = ipc_tx.send(ShellCommand::LaunchApp { app_id });
                }
                None => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_toast_text(SharedString::from(format!("{} is not installed", slot.name)));
                    }
                }
            }
        });
    }

    // Voice assistant: push-to-talk toggle (mic button, dial long-press, V in host dev).
    {
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        ui.on_voice_toggle(move || {
            let busy = matches!(state.borrow().voice.phase, VoicePhase::Connecting | VoicePhase::Listening);
            let _ = ipc_tx.send(if busy { ShellCommand::VoiceStop } else { ShellCommand::VoiceStart });
        });
    }

    // Touch actions on the native app screens (`AppData.act` in ui/apps.slint).
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let volume_scrub = volume_scrub.clone();
        ui.global::<AppData>().on_act(move |name, arg| {
            let Some(ui) = ui_weak.upgrade() else { return };
            use apps::Effect;
            if name == "back" {
                ui.invoke_back_pressed();
                return;
            }
            let effect = {
                let mut st = state.borrow_mut();
                let st = &mut *st;
                match name.as_str() {
                    "play" => Effect::Send(ShellCommand::MediaTogglePlay),
                    "prev" => Effect::Send(ShellCommand::MediaPrev),
                    "next" => Effect::Send(ShellCommand::MediaNext),
                    "devices" => apps::toggle_devices(&mut st.nav, &st.spotify),
                    "transfer" => {
                        st.nav.device_focus = arg;
                        apps::on_click(&mut st.nav, &st.spotify, &st.spotify_devices, &st.bluetooth)
                    }
                    // Bluetooth sheet tap: arg = item (0 = on/off switch).
                    "bt" => {
                        st.nav.bt_focus = arg;
                        apps::bt_activate(arg, &st.bluetooth)
                    }
                    "bt-close" => apps::on_back(&mut st.nav, &st.spotify),
                    "bt-answer" => Effect::Send(ShellCommand::ConfirmPairing { accept: arg == 1 }),
                    "volume" => Effect::SetVolume(arg),
                    "focus" => {
                        st.nav.focus = arg;
                        Effect::None
                    }
                    "row" => {
                        st.nav.focus = arg;
                        if arg != apps::ROW_BRIGHTNESS {
                            st.nav.adjusting = false;
                        }
                        apps::settings_activate(&mut st.nav, arg, &st.spotify)
                    }
                    // Slider tap: arg = pct * 100 + row.
                    "slider" => {
                        let (pct, row) = (arg / 100, arg % 100);
                        st.nav.focus = row;
                        if row == apps::ROW_BRIGHTNESS { Effect::SetBrightness(pct.clamp(10, 100)) } else { Effect::None }
                    }
                    "voice" => Effect::VoiceToggle,
                    _ => Effect::None,
                }
            };
            apply_app_effect(&ui, &state, &ipc_tx, &volume_scrub, effect);
        });
    }

    // "Set up a phone again?" answer: only a confirmation on the device restarts setup.
    {
        let ui_weak = ui.as_weak();
        let ipc_tx = ipc_tx.clone();
        ui.on_setup_confirm_answer(move |accept| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_setup_confirm_visible(false);
            if accept {
                let _ = ipc_tx.send(ShellCommand::RestartOnboarding);
            }
        });
    }

    // First-boot setup: pairing answer and skip
    {
        let ipc_tx = ipc_tx.clone();
        ui.on_onboarding_answer(move |accept| {
            let _ = ipc_tx.send(ShellCommand::ConfirmPairing { accept });
        });
    }
    {
        let ipc_tx = ipc_tx.clone();
        let state = state.clone();
        ui.on_onboarding_pair(move |idx| {
            let address = state
                .borrow()
                .onboarding
                .as_ref()
                .and_then(|o| o.nearby.get(idx.max(0) as usize))
                .map(|p| p.address.clone());
            if let Some(address) = address {
                let _ = ipc_tx.send(ShellCommand::PairPhone { address });
            }
        });
    }
    {
        let ipc_tx = ipc_tx.clone();
        ui.on_onboarding_accept_suggestion(move || {
            let _ = ipc_tx.send(ShellCommand::AcceptSetupSuggestion);
        });
    }
    {
        let ipc_tx = ipc_tx.clone();
        ui.on_onboarding_skip(move || {
            let _ = ipc_tx.send(ShellCommand::SkipOnboarding);
        });
    }

    // Touch / pointer activity -> superbirdd (resets the display idle timer; a touch on a
    // sleeping screen only wakes it). See src/activity.rs.
    {
        use slint::winit_030::{winit::event::{ElementState, TouchPhase, WindowEvent}, EventResult, WinitWindowAccessor};
        let state = state.clone();
        let ipc_tx = ipc_tx.clone();
        let mut gate = activity::ActivityGate::default();
        ui.window().on_winit_window_event(move |_, event| {
            let input = match event {
                WindowEvent::Touch(t) => match t.phase {
                    TouchPhase::Started => activity::Input::PressStart,
                    TouchPhase::Moved => activity::Input::Activity,
                    TouchPhase::Ended | TouchPhase::Cancelled => activity::Input::PressEnd,
                },
                WindowEvent::MouseInput { state: ElementState::Pressed, .. } => activity::Input::PressStart,
                WindowEvent::MouseInput { state: ElementState::Released, .. } => activity::Input::PressEnd,
                WindowEvent::MouseWheel { .. } => activity::Input::Activity,
                WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                    activity::Input::Activity
                }
                _ => return EventResult::Propagate,
            };
            let display_on = state.borrow().display_on;
            let decision = gate.on_input(input, display_on, std::time::Instant::now());
            if decision.ping {
                let _ = ipc_tx.send(ShellCommand::UserActivity);
            }
            if decision.swallow {
                EventResult::PreventDefault
            } else {
                EventResult::Propagate
            }
        });
    }

    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::dev_keys_enabled;

    #[test]
    fn dev_keys_default_on_and_can_be_disabled() {
        assert!(dev_keys_enabled(None));
        assert!(dev_keys_enabled(Some("1")));
        assert!(dev_keys_enabled(Some("")));
        for off in ["0", "false", "OFF", " no "] {
            assert!(!dev_keys_enabled(Some(off)), "{off:?} should disable dev keys");
        }
    }
}
