//! "Today" data for the home screen: live weather and the next agenda item.
//!
//! - **Weather** comes from Open-Meteo (free, no API key) for the city set in the Weather
//!   app's config (`city`, `units`), with `SUPERBIRD_WEATHER_CITY` / `SUPERBIRD_WEATHER_UNITS`
//!   as a fallback. Only the city name (geocoding) and its coordinates (forecast) are sent.
//! - **Agenda** comes from the calendar link (`.ics`) set on the phone during setup (stored
//!   as the Calendar app's `ics_url` config; `SUPERBIRD_CALENDAR_ICS` as a fallback), see
//!   `calendar.rs`. Without a link, the Calendar app's KV `events` (today only) are used.
//!
//! The daemon owns this data: it pushes `WeatherUpdated` / `AgendaUpdated` to the shell and
//! merges it into the Weather and Calendar apps' QuickJS widget state (see `widget_live_state`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Timelike;
use serde_json::{json, Value};
use superbird_protocol::{AgendaItem, DayForecast, DaemonEvent, HourForecast, WeatherState};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::state::AppState;

pub const WEATHER_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000002";
pub const CALENDAR_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000003";

const WEATHER_REFRESH: Duration = Duration::from_secs(15 * 60);
const WEATHER_RETRY: Duration = Duration::from_secs(2 * 60);
const TICK: Duration = Duration::from_secs(20);
const CALENDAR_REFRESH: Duration = Duration::from_secs(15 * 60);
const CALENDAR_RETRY: Duration = Duration::from_secs(3 * 60);

/// Latest values, kept in `DaemonState`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Today {
    pub weather: Option<WeatherState>,
    pub weather_note: Option<String>,
    pub next_event: Option<AgendaItem>,
    /// Coming week for the Calendar screen.
    pub upcoming: Vec<AgendaItem>,
    /// Why the agenda is empty or stale, e.g. "Add a calendar link in phone setup".
    pub agenda_note: Option<String>,
    /// "10:42" and "Wed, Nov 25" for the Calendar app's widget (refreshed each minute).
    pub time: String,
    pub date: String,
}

impl Today {
    pub fn weather_event(&self) -> DaemonEvent {
        DaemonEvent::WeatherUpdated {
            weather: self.weather.clone(),
            note: self.weather_note.clone(),
        }
    }

    pub fn agenda_event(&self) -> DaemonEvent {
        DaemonEvent::AgendaUpdated {
            next: self.next_event.clone(),
            upcoming: self.upcoming.clone(),
            note: self.agenda_note.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeatherConfig {
    pub city: String,
    /// "F" or "C".
    pub unit: String,
}

fn app_store(apps_dir: &Path, app_id: &str, file: &str) -> PathBuf {
    apps_dir.join(".store").join(app_id).join(file)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn normalize_unit(raw: Option<&str>) -> String {
    match raw.map(|u| u.trim().to_ascii_uppercase()) {
        Some(u) if u.starts_with('C') => "C".into(),
        _ => "F".into(),
    }
}

/// Weather app config, then environment fallback. `None` when no city is set.
pub fn weather_config(apps_dir: &Path) -> Option<WeatherConfig> {
    let cfg = read_json(&app_store(apps_dir, WEATHER_APP_ID, "config.json")).unwrap_or(Value::Null);
    let env_city = std::env::var("SUPERBIRD_WEATHER_CITY").ok();
    let city = cfg
        .get("city")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(env_city)
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())?;
    let env_unit = std::env::var("SUPERBIRD_WEATHER_UNITS").ok();
    let unit = normalize_unit(cfg.get("units").and_then(Value::as_str).or(env_unit.as_deref()));
    Some(WeatherConfig { city, unit })
}

/// Sets the Weather app's `city` and `units` (keeping any other config keys).
pub fn write_weather_config(apps_dir: &Path, city: &str, unit: &str) -> std::io::Result<()> {
    let path = app_store(apps_dir, WEATHER_APP_ID, "config.json");
    let mut cfg = read_json(&path)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    cfg.insert("city".into(), json!(city));
    cfg.insert("units".into(), json!(normalize_unit(Some(unit))));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&Value::Object(cfg))?)
}

/// Calendar feed link: the Calendar app's `ics_url`, else `SUPERBIRD_CALENDAR_ICS`.
pub fn calendar_url(apps_dir: &Path) -> Option<String> {
    read_json(&app_store(apps_dir, CALENDAR_APP_ID, "config.json"))
        .and_then(|c| c.get("ics_url").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| std::env::var("SUPERBIRD_CALENDAR_ICS").ok())
        .and_then(|u| crate::calendar::normalize_url(&u))
}

/// Sets (or, with an empty link, clears) the Calendar app's `ics_url`.
pub fn write_calendar_url(apps_dir: &Path, url: &str) -> std::io::Result<()> {
    let path = app_store(apps_dir, CALENDAR_APP_ID, "config.json");
    let mut cfg = read_json(&path)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if url.trim().is_empty() {
        cfg.remove("ics_url");
    } else {
        cfg.insert("ics_url".into(), json!(url.trim()));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&Value::Object(cfg))?)
}

/// Today's agenda as saved by the Calendar app (empty when nothing was saved).
pub fn read_agenda(apps_dir: &Path) -> Vec<AgendaItem> {
    read_json(&app_store(apps_dir, CALENDAR_APP_ID, "kv.json"))
        .and_then(|kv| kv.get("events").cloned())
        .and_then(|events| serde_json::from_value(events).ok())
        .unwrap_or_default()
}

/// Minutes after midnight for "2:00 PM", "2 pm", "14:00" or "9:05am".
pub fn parse_time_minutes(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    let (body, meridiem) = if let Some(b) = s.strip_suffix("am") {
        (b.trim(), Some(false))
    } else if let Some(b) = s.strip_suffix("pm") {
        (b.trim(), Some(true))
    } else {
        (s.as_str(), None)
    };
    let (h, m) = match body.split_once(':') {
        Some((h, m)) => (h.trim().parse::<u32>().ok()?, m.trim().parse::<u32>().ok()?),
        None => (body.parse::<u32>().ok()?, 0),
    };
    if m > 59 {
        return None;
    }
    let h = match meridiem {
        Some(pm) => {
            if !(1..=12).contains(&h) {
                return None;
            }
            (h % 12) + if pm { 12 } else { 0 }
        }
        None if h <= 23 => h,
        None => return None,
    };
    Some(h * 60 + m)
}

/// Earliest item at or after `now_min` (minutes after midnight). Unparseable times are skipped.
pub fn next_agenda(items: &[AgendaItem], now_min: u32) -> Option<AgendaItem> {
    items
        .iter()
        .filter_map(|i| parse_time_minutes(&i.time).map(|m| (m, i)))
        .filter(|(m, _)| *m >= now_min)
        .min_by_key(|(m, _)| *m)
        .map(|(_, i)| i.clone())
}

/// WMO weather code (Open-Meteo `weather_code`) -> (condition text, bundled icon id).
pub fn describe_wmo(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("Clear", "sun"),
        1 => ("Mostly Clear", "cloud-sun"),
        2 => ("Partly Cloudy", "cloud-sun"),
        3 => ("Overcast", "cloud"),
        45 | 48 => ("Fog", "cloud"),
        51..=57 => ("Drizzle", "rain"),
        61..=67 => ("Rain", "rain"),
        71..=77 => ("Snow", "snow"),
        80..=82 => ("Showers", "rain"),
        85 | 86 => ("Snow Showers", "snow"),
        95..=99 => ("Thunderstorms", "rain"),
        _ => ("Unknown", "cloud"),
    }
}

/// Splits "Manvel, TX" into ("Manvel", Some("tx")) for the geocoder query and tie-breaking.
fn split_city(city: &str) -> (&str, Option<String>) {
    match city.split_once(',') {
        Some((name, hint)) => (name.trim(), Some(hint.trim().to_ascii_lowercase()).filter(|h| !h.is_empty())),
        None => (city.trim(), None),
    }
}

/// Picks (lat, lon) from an Open-Meteo geocoding response, preferring a result whose region
/// or country matches `hint`.
pub fn pick_location(geo: &Value, hint: Option<&str>) -> Option<(f64, f64)> {
    let results = geo.get("results")?.as_array()?;
    let matches_hint = |r: &Value| {
        let Some(h) = hint else { return false };
        ["admin1", "country", "country_code"].iter().any(|k| {
            r.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|v| v.to_ascii_lowercase().starts_with(h) || v.eq_ignore_ascii_case(h))
        })
    };
    let best = results.iter().find(|r| matches_hint(r)).or_else(|| results.first())?;
    Some((best.get("latitude")?.as_f64()?, best.get("longitude")?.as_f64()?))
}

/// Builds the weather (current conditions, next hours, week) from an Open-Meteo response.
pub fn parse_forecast(cfg: &WeatherConfig, fc: &Value) -> Option<WeatherState> {
    let current = fc.get("current")?;
    let temp = current.get("temperature_2m")?.as_f64()?;
    let code = current.get("weather_code")?.as_i64()?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
    let daily = fc.get("daily")?;
    let col = |obj: &Value, k: &str| obj.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let (condition, icon) = describe_wmo(code);

    let d_max = col(daily, "temperature_2m_max");
    let d_min = col(daily, "temperature_2m_min");
    let d_code = col(daily, "weather_code");
    let d_pop = col(daily, "precipitation_probability_max");
    let d_time = col(daily, "time");
    let pct = |v: Option<&Value>| v.and_then(Value::as_f64).map(|p| p.clamp(0.0, 100.0).round() as u8).unwrap_or(0);
    let daily_list: Vec<DayForecast> = (0..d_max.len().min(d_min.len()).min(7))
        .filter_map(|i| {
            let (cond, icon) = describe_wmo(d_code.get(i).and_then(Value::as_i64).unwrap_or(code));
            let label = if i == 0 {
                "Today".to_string()
            } else {
                d_time
                    .get(i)
                    .and_then(Value::as_str)
                    .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                    .map(|d| d.format("%a").to_string())
                    .unwrap_or_default()
            };
            Some(DayForecast {
                label,
                high: d_max[i].as_f64()?.round() as i32,
                low: d_min[i].as_f64()?.round() as i32,
                icon: icon.to_string(),
                condition: cond.to_string(),
                precip_pct: pct(d_pop.get(i)),
            })
        })
        .collect();

    // Hourly entries from the current hour on. Times are local ("2026-11-25T14:00").
    let mut hourly_list = Vec::new();
    if let Some(hourly) = fc.get("hourly") {
        let h_time = col(hourly, "time");
        let h_temp = col(hourly, "temperature_2m");
        let h_code = col(hourly, "weather_code");
        let h_pop = col(hourly, "precipitation_probability");
        let now_hour = current
            .get("time")
            .and_then(Value::as_str)
            .map(|t| t.get(..13).unwrap_or(t).to_string())
            .unwrap_or_default();
        let first = h_time
            .iter()
            .position(|t| t.as_str().is_some_and(|t| t.get(..13).unwrap_or(t) >= now_hour.as_str()))
            .unwrap_or(0);
        for i in first..h_time.len().min(h_temp.len()) {
            if hourly_list.len() == 12 {
                break;
            }
            let Some(t) = h_temp[i].as_f64() else { continue };
            let label = if hourly_list.is_empty() {
                "Now".to_string()
            } else {
                h_time[i]
                    .as_str()
                    .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").ok())
                    .map(|dt| {
                        let h = dt.hour();
                        let h12 = match h % 12 { 0 => 12, x => x };
                        format!("{h12} {}", if h < 12 { "AM" } else { "PM" })
                    })
                    .unwrap_or_default()
            };
            hourly_list.push(HourForecast {
                label,
                temp: t.round() as i32,
                icon: describe_wmo(h_code.get(i).and_then(Value::as_i64).unwrap_or(code)).1.to_string(),
                precip_pct: pct(h_pop.get(i)),
            });
        }
    }

    let today = daily_list.first();
    Some(WeatherState {
        city: split_city(&cfg.city).0.to_string(),
        temp: temp.round() as i32,
        high: today.map(|d| d.high).or_else(|| d_max.first()?.as_f64().map(|v| v.round() as i32))?,
        low: today.map(|d| d.low).or_else(|| d_min.first()?.as_f64().map(|v| v.round() as i32))?,
        unit: cfg.unit.clone(),
        condition: condition.to_string(),
        icon: icon.to_string(),
        feels_like: num(current, "apparent_temperature").unwrap_or(temp).round() as i32,
        humidity: num(current, "relative_humidity_2m").unwrap_or(0.0).clamp(0.0, 100.0).round() as u8,
        wind: num(current, "wind_speed_10m").unwrap_or(0.0).round() as i32,
        precip_pct: today.map(|d| d.precip_pct).unwrap_or(0),
        hourly: hourly_list,
        daily: daily_list,
    })
}

struct WeatherClient {
    pub(crate) http: reqwest::Client,
    geocache: Mutex<HashMap<String, (f64, f64)>>,
}

impl WeatherClient {
    fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent("ThingOS/0.1 (+https://github.com/ajking15/thingos)")
                .build()
                .unwrap_or_default(),
            geocache: Mutex::new(HashMap::new()),
        }
    }

    async fn get_json(&self, url: url::Url) -> Result<Value, String> {
        let resp = self.http.get(url).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }

    async fn fetch(&self, cfg: &WeatherConfig) -> Result<WeatherState, String> {
        let key = cfg.city.to_ascii_lowercase();
        let cached = self.geocache.lock().await.get(&key).copied();
        let (lat, lon) = match cached {
            Some(ll) => ll,
            None => {
                let (name, hint) = split_city(&cfg.city);
                let url = url::Url::parse_with_params(
                    "https://geocoding-api.open-meteo.com/v1/search",
                    &[("name", name), ("count", "10"), ("language", "en"), ("format", "json")],
                )
                .map_err(|e| e.to_string())?;
                let geo = self.get_json(url).await?;
                let ll = pick_location(&geo, hint.as_deref()).ok_or_else(|| format!("City “{}” not found", cfg.city))?;
                self.geocache.lock().await.insert(key, ll);
                ll
            }
        };
        let (unit, wind_unit) = if cfg.unit == "C" { ("celsius", "kmh") } else { ("fahrenheit", "mph") };
        // SUPERBIRD_FORECAST_URL points at a mock server in tests and host dev.
        let base = std::env::var("SUPERBIRD_FORECAST_URL").unwrap_or_else(|_| "https://api.open-meteo.com/v1/forecast".into());
        let url = url::Url::parse_with_params(
            &base,
            &[
                ("latitude", lat.to_string().as_str()),
                ("longitude", lon.to_string().as_str()),
                ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code"),
                ("hourly", "temperature_2m,weather_code,precipitation_probability"),
                ("daily", "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max"),
                ("temperature_unit", unit),
                ("wind_speed_unit", wind_unit),
                ("timezone", "auto"),
                ("forecast_days", "7"),
            ],
        )
        .map_err(|e| e.to_string())?;
        let fc = self.get_json(url).await?;
        parse_forecast(cfg, &fc).ok_or_else(|| "Unexpected weather response".to_string())
    }
}

/// Live fields merged into a QuickJS widget's state before it renders, for the first-party
/// apps whose widgets show this data. Other apps get nothing extra.
pub fn widget_live_state(app_id: Uuid, today: &Today) -> Option<serde_json::Map<String, Value>> {
    let mut m = serde_json::Map::new();
    if app_id.to_string() == WEATHER_APP_ID {
        if let Some(w) = &today.weather {
            m.insert("temp".into(), json!(w.temp));
            m.insert("condition".into(), json!(w.condition));
            m.insert("city".into(), json!(w.city));
            m.insert("high".into(), json!(w.high));
            m.insert("low".into(), json!(w.low));
        }
    } else if app_id.to_string() == CALENDAR_APP_ID {
        m.insert("time".into(), json!(today.time));
        m.insert("date".into(), json!(today.date));
        m.insert(
            "next_event".into(),
            match &today.next_event {
                Some(e) => json!(format!("{} · {}", e.title, e.time)),
                None => json!("Nothing else today"),
            },
        );
    } else {
        return None;
    }
    Some(m)
}

/// Current local time that follows time-zone changes without a restart.
///
/// chrono's `Local` only reloads the zone when the `/etc/localtime` symlink's own mtime
/// changes. On the device that symlink is fixed and systemd-timedated re-points
/// `/var/lib/timezone/localtime` behind it, so `Local` would stay on the old zone. glibc's
/// `tzset()` (with `TZ` unset) re-reads `/etc/localtime` when the file it resolves to changes,
/// so the offset comes from `tzset` + `localtime_r` instead. No environment is modified.
pub fn local_now() -> chrono::NaiveDateTime {
    local_from_unix(chrono::Utc::now().timestamp())
}

/// Local wall time of a Unix timestamp, in the device's current zone (see `local_now`).
pub fn local_from_unix(ts: i64) -> chrono::NaiveDateTime {
    // POSIX; present in glibc and macOS libc, but not exported by the `libc` crate everywhere.
    extern "C" {
        fn tzset();
    }
    let now = chrono::DateTime::from_timestamp(ts, 0).unwrap_or_default();
    let secs = ts as libc::time_t;
    // SAFETY: `tzset` and `localtime_r` only read process state; `tm` is a plain C struct
    // that `localtime_r` fills in, and we check its return value before using it.
    let offset_secs = unsafe {
        tzset();
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&secs, &mut tm).is_null() {
            0
        } else {
            tm.tm_gmtoff as i32
        }
    };
    let offset = chrono::FixedOffset::east_opt(offset_secs)
        .unwrap_or_else(|| chrono::FixedOffset::east_opt(0).expect("zero offset is valid"));
    now.with_timezone(&offset).naive_local()
}

fn clock_strings() -> (String, String, u32) {
    let now = local_now();
    let h = match now.hour() % 12 {
        0 => 12,
        h => h,
    };
    (
        format!("{h}:{:02}", now.minute()),
        now.format("%a, %b %-d").to_string(),
        now.hour() * 60 + now.minute(),
    )
}

/// Background loop: refreshes the agenda/clock every tick and weather every 15 minutes (or
/// when the Weather app's city/units change), emitting events only when something changed.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let client = WeatherClient::new();
        let apps_dir = state.config.apps_dir.clone();
        let mut last_cfg: Option<WeatherConfig> = None;
        let mut last_fetch: Option<(Instant, bool)> = None; // (when, succeeded)
        // Calendar feed: parsed occurrences only (the raw feed is dropped after parsing).
        let mut cal_url: Option<String> = None;
        let mut cal_fetch: Option<(Instant, bool)> = None;
        let mut cal_occ: Vec<crate::calendar::Occurrence> = Vec::new();
        let mut cal_error: Option<String> = None;
        let mut ticker = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.today_refresh.notified() => {
                    last_fetch = None;
                    cal_fetch = None;
                }
            }

            // Calendar feed (every 15 minutes, or when the link changes).
            let url = calendar_url(&apps_dir);
            if url != cal_url {
                cal_url = url.clone();
                cal_fetch = None;
                cal_occ.clear();
                cal_error = None;
            }
            if let Some(url) = &url {
                let due = match cal_fetch {
                    None => true,
                    Some((at, ok)) => at.elapsed() >= if ok { CALENDAR_REFRESH } else { CALENDAR_RETRY },
                };
                if due {
                    match crate::calendar::fetch(&client.http, url).await {
                        Ok(feed) => {
                            let from = local_now().date().and_time(chrono::NaiveTime::MIN);
                            let to = from + chrono::Duration::days(crate::calendar::WINDOW_DAYS);
                            cal_occ = crate::calendar::occurrences(&feed, from, to, &local_from_unix);
                            info!(events = cal_occ.len(), "Calendar feed updated");
                            cal_error = None;
                            cal_fetch = Some((Instant::now(), true));
                        }
                        Err(err) => {
                            warn!(%err, "Calendar fetch failed");
                            cal_error = Some(err);
                            cal_fetch = Some((Instant::now(), false));
                        }
                    }
                }
            }

            // Agenda + clock text.
            let (time, date, now_min) = clock_strings();
            let now = local_now();
            let (next, upcoming, note) = if url.is_some() {
                let note = match (&cal_error, cal_occ.is_empty()) {
                    (Some(err), true) => Some(err.clone()),
                    (Some(_), false) => Some("Showing the last calendar update".to_string()),
                    (None, true) if cal_fetch.is_none() => Some("Loading your calendar…".to_string()),
                    (None, true) => Some("Nothing on your calendar this week".to_string()),
                    (None, false) => None,
                };
                let upcoming = crate::calendar::agenda(&cal_occ, now);
                let note = if upcoming.is_empty() && note.is_none() { Some("Nothing else this week".to_string()) } else { note };
                (crate::calendar::next_today(&cal_occ, now), upcoming, note)
            } else {
                let items = read_agenda(&apps_dir);
                let mut today: Vec<AgendaItem> = items
                    .iter()
                    .filter(|i| parse_time_minutes(&i.time).is_some_and(|m| m >= now_min))
                    .cloned()
                    .map(|mut i| {
                        i.day = "Today".into();
                        i
                    })
                    .collect();
                today.sort_by_key(|i| parse_time_minutes(&i.time));
                (
                    next_agenda(&items, now_min),
                    today,
                    Some("Add a calendar link in phone setup (Settings → Set up phone again)".to_string()),
                )
            };
            let (agenda_changed, clock_changed) = {
                let mut st = state.inner.lock().await;
                let agenda_changed =
                    st.today.next_event != next || st.today.upcoming != upcoming || st.today.agenda_note != note;
                let clock_changed = st.today.time != time || st.today.date != date;
                st.today.next_event = next;
                st.today.upcoming = upcoming;
                st.today.agenda_note = note;
                st.today.time = time;
                st.today.date = date;
                (agenda_changed, clock_changed)
            };
            if agenda_changed {
                let ev = state.inner.lock().await.today.agenda_event();
                state.emit(ev);
            }
            if agenda_changed || clock_changed {
                state.refresh_app_widgets(Uuid::parse_str(CALENDAR_APP_ID).unwrap_or_default()).await;
            }

            // Weather.
            let cfg = weather_config(&apps_dir);
            let cfg_changed = cfg != last_cfg;
            let due = match last_fetch {
                None => true,
                Some((at, ok)) => at.elapsed() >= if ok { WEATHER_REFRESH } else { WEATHER_RETRY },
            };
            if !(cfg_changed || due) {
                continue;
            }
            last_cfg = cfg.clone();
            let (weather, note) = match &cfg {
                None => (None, Some("Set a city in the Weather app".to_string())),
                Some(cfg) => match client.fetch(cfg).await {
                    Ok(w) => {
                        info!(city = %w.city, temp = w.temp, condition = %w.condition, "Weather updated");
                        last_fetch = Some((Instant::now(), true));
                        (Some(w), None)
                    }
                    Err(err) => {
                        warn!(%err, city = %cfg.city, "Weather fetch failed");
                        last_fetch = Some((Instant::now(), false));
                        // Keep showing the last good reading rather than blanking the card.
                        let prev = state.inner.lock().await.today.weather.clone();
                        let note = if prev.is_some() { None } else { Some("Weather unavailable".to_string()) };
                        (prev, note)
                    }
                },
            };
            if cfg.is_none() {
                last_fetch = Some((Instant::now(), true));
            }
            let changed = {
                let mut st = state.inner.lock().await;
                let changed = st.today.weather != weather || st.today.weather_note != note;
                st.today.weather = weather;
                st.today.weather_note = note;
                changed
            };
            if changed {
                debug!("Weather state changed");
                let ev = state.inner.lock().await.today.weather_event();
                state.emit(ev);
                state.refresh_app_widgets(Uuid::parse_str(WEATHER_APP_ID).unwrap_or_default()).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(time: &str, title: &str) -> AgendaItem {
        AgendaItem { time: time.into(), title: title.into(), location: String::new(), day: String::new(), duration: String::new() }
    }

    #[test]
    fn local_now_matches_the_system_zone() {
        let drift = (local_now() - chrono::Local::now().naive_local()).num_seconds().abs();
        assert!(drift <= 2, "offset disagrees with the system zone by {drift}s");
    }

    /// Reproduces the device's layout (/etc/localtime -> /var/lib/timezone/localtime ->
    /// zoneinfo) and switches zones the way systemd-timedated does (atomic rename of a new
    /// symlink). Rewrites /etc/localtime, so it only runs on request, as root, in a throwaway
    /// Linux container:
    /// `cargo test -p superbird-daemon -- --ignored time_zone_change_is_seen_without_restart`
    #[test]
    #[ignore]
    fn time_zone_change_is_seen_without_restart() {
        use std::os::unix::fs::symlink;
        let state = std::path::Path::new("/var/lib/timezone");
        std::fs::create_dir_all(state).unwrap();
        let point = |zone: &str| {
            let tmp = state.join(".localtime.tmp");
            let _ = std::fs::remove_file(&tmp);
            symlink(format!("/usr/share/zoneinfo/{zone}"), &tmp).unwrap();
            std::fs::rename(&tmp, state.join("localtime")).unwrap();
        };
        point("UTC");
        let _ = std::fs::remove_file("/etc/localtime");
        symlink("../var/lib/timezone/localtime", "/etc/localtime").unwrap();

        // Offset from UTC in whole minutes, rounded: the two clock reads are microseconds apart.
        let skew = || ((local_now() - chrono::Utc::now().naive_utc()).num_seconds() as f64 / 60.0).round() as i64;
        assert_eq!(skew(), 0, "starts in UTC");

        point("Asia/Kolkata"); // UTC+5:30 all year, no DST ambiguity
        assert_eq!(skew(), 330, "follows the new zone without a restart");
    }

    #[test]
    fn parses_agenda_times() {
        assert_eq!(parse_time_minutes("2:00 PM"), Some(14 * 60));
        assert_eq!(parse_time_minutes("12:15 am"), Some(15));
        assert_eq!(parse_time_minutes("12 PM"), Some(12 * 60));
        assert_eq!(parse_time_minutes("9:05am"), Some(9 * 60 + 5));
        assert_eq!(parse_time_minutes("14:30"), Some(14 * 60 + 30));
        assert_eq!(parse_time_minutes("13:00 PM"), None);
        assert_eq!(parse_time_minutes("soon"), None);
    }

    #[test]
    fn next_agenda_item_is_the_earliest_upcoming() {
        let items = vec![item("4:30 PM", "Bring-up"), item("2:00 PM", "Sync"), item("9:00 AM", "Standup"), item("tbd", "?")];
        assert_eq!(next_agenda(&items, 10 * 60).unwrap().title, "Sync");
        assert_eq!(next_agenda(&items, 14 * 60).unwrap().title, "Sync", "an event starting now still counts");
        assert_eq!(next_agenda(&items, 17 * 60), None);
    }

    #[test]
    fn wmo_codes_map_to_bundled_icons() {
        assert_eq!(describe_wmo(0), ("Clear", "sun"));
        assert_eq!(describe_wmo(2).1, "cloud-sun");
        assert_eq!(describe_wmo(63).1, "rain");
        assert_eq!(describe_wmo(75).1, "snow");
        assert_eq!(describe_wmo(1234).0, "Unknown");
    }

    #[test]
    fn picks_location_using_region_hint() {
        let geo = json!({"results": [
            {"name": "Manvel", "latitude": 1.0, "longitude": 2.0, "admin1": "North Dakota", "country_code": "US"},
            {"name": "Manvel", "latitude": 29.46, "longitude": -95.36, "admin1": "Texas", "country_code": "US"},
        ]});
        assert_eq!(pick_location(&geo, Some("tex")), Some((29.46, -95.36)));
        assert_eq!(pick_location(&geo, Some("zz")), Some((1.0, 2.0)), "falls back to the first result");
        assert_eq!(pick_location(&json!({}), None), None);
    }

    #[test]
    fn parses_open_meteo_forecast() {
        let cfg = WeatherConfig { city: "Manvel, TX".into(), unit: "F".into() };
        let fc = json!({
            "current": {"temperature_2m": 71.6, "weather_code": 2},
            "daily": {"temperature_2m_max": [76.2], "temperature_2m_min": [57.9]}
        });
        let w = parse_forecast(&cfg, &fc).unwrap();
        assert_eq!((w.temp, w.high, w.low), (72, 76, 58));
        assert_eq!(w.feels_like, 72, "falls back to the temperature");
        assert!(w.hourly.is_empty());
        assert_eq!(w.city, "Manvel");
        assert_eq!((w.condition.as_str(), w.icon.as_str()), ("Partly Cloudy", "cloud-sun"));
        assert!(parse_forecast(&cfg, &json!({"current": {}})).is_none());
    }

    #[test]
    fn parses_hourly_and_weekly_forecast() {
        let cfg = WeatherConfig { city: "Austin".into(), unit: "F".into() };
        let fc = json!({
            "current": {"time": "2026-11-25T14:15", "temperature_2m": 70.0, "apparent_temperature": 68.4,
                        "relative_humidity_2m": 41, "wind_speed_10m": 8.6, "weather_code": 0},
            "hourly": {
                "time": ["2026-11-25T13:00", "2026-11-25T14:00", "2026-11-25T15:00", "2026-11-25T23:00", "2026-11-26T00:00"],
                "temperature_2m": [69.0, 70.2, 71.0, 60.0, 59.0],
                "weather_code": [0, 0, 2, 61, 3],
                "precipitation_probability": [0, 0, 10, 60, 20]
            },
            "daily": {
                "time": ["2026-11-25", "2026-11-26"],
                "weather_code": [0, 61],
                "temperature_2m_max": [74.0, 66.0],
                "temperature_2m_min": [55.0, 50.0],
                "precipitation_probability_max": [10, 80]
            }
        });
        let w = parse_forecast(&cfg, &fc).unwrap();
        assert_eq!((w.feels_like, w.humidity, w.wind, w.precip_pct), (68, 41, 9, 10));
        let hours: Vec<(&str, i32, &str)> = w.hourly.iter().map(|h| (h.label.as_str(), h.temp, h.icon.as_str())).collect();
        assert_eq!(hours, vec![("Now", 70, "sun"), ("3 PM", 71, "cloud-sun"), ("11 PM", 60, "rain"), ("12 AM", 59, "cloud")]);
        let days: Vec<(&str, i32, i32, u8)> = w.daily.iter().map(|d| (d.label.as_str(), d.high, d.low, d.precip_pct)).collect();
        assert_eq!(days, vec![("Today", 74, 55, 10), ("Thu", 66, 50, 80)]);
    }

    #[test]
    fn reads_weather_config_and_agenda_from_app_stores() {
        let dir = std::env::temp_dir().join(format!("thingos-today-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = dir.join(".store").join(WEATHER_APP_ID);
        let c = dir.join(".store").join(CALENDAR_APP_ID);
        std::fs::create_dir_all(&w).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(w.join("config.json"), r#"{"city":" Manvel, TX ","units":"celsius"}"#).unwrap();
        std::fs::write(c.join("kv.json"), r#"{"events":[{"time":"2:00 PM","title":"Sync","location":"Meet"}]}"#).unwrap();
        assert_eq!(
            weather_config(&dir),
            Some(WeatherConfig { city: "Manvel, TX".into(), unit: "C".into() })
        );
        assert_eq!(
            read_agenda(&dir),
            vec![AgendaItem {
                time: "2:00 PM".into(),
                title: "Sync".into(),
                location: "Meet".into(),
                day: String::new(),
                duration: String::new(),
            }]
        );
        assert_eq!(calendar_url(&dir), None);
        write_calendar_url(&dir, "webcal://example.com/cal.ics").unwrap();
        assert_eq!(calendar_url(&dir), Some("https://example.com/cal.ics".into()));
        write_calendar_url(&dir, "").unwrap();
        assert_eq!(calendar_url(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn widget_live_state_only_for_first_party_widgets() {
        let today = Today {
            weather: Some(WeatherState {
                city: "Manvel".into(),
                temp: 72,
                high: 76,
                low: 58,
                unit: "F".into(),
                condition: "Clear".into(),
                icon: "sun".into(),
                feels_like: 72,
                humidity: 0,
                wind: 0,
                precip_pct: 0,
                hourly: vec![],
                daily: vec![],
            }),
            time: "10:42".into(),
            date: "Wed, Nov 25".into(),
            ..Default::default()
        };
        let w = widget_live_state(Uuid::parse_str(WEATHER_APP_ID).unwrap(), &today).unwrap();
        assert_eq!(w["temp"], json!(72));
        let c = widget_live_state(Uuid::parse_str(CALENDAR_APP_ID).unwrap(), &today).unwrap();
        assert_eq!(c["next_event"], json!("Nothing else today"));
        assert!(widget_live_state(Uuid::nil(), &today).is_none());
    }
}
