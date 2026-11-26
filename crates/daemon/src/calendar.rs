//! Calendar feed: reads an iCalendar (`.ics`) link and lists the coming week's events.
//!
//! The Car Thing has no keyboard, so the link is entered on the phone during setup (Google
//! Calendar's "secret address in iCal format", an iCloud public calendar, Outlook's published
//! ICS, ...). The daemon fetches it every 15 minutes over the phone's tether.
//!
//! Supported: UTC, floating, `TZID=` and all-day (`VALUE=DATE`) times; `RRULE` with
//! `FREQ=DAILY|WEEKLY|MONTHLY|YEARLY`, `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY` (incl. `2TU`,
//! `-1FR` for monthly) and `BYMONTHDAY`; `EXDATE`; moved occurrences (`RECURRENCE-ID`);
//! cancelled events. Times are converted to the device's local zone.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Weekday};
use superbird_protocol::AgendaItem;

/// Largest feed we read; bigger feeds are refused rather than risking the daemon's 40 MB cap.
pub const MAX_FEED_BYTES: usize = 4 * 1024 * 1024;
/// How many days (including today) the Calendar screen shows.
pub const WINDOW_DAYS: i64 = 7;
/// At most this many upcoming items are kept.
pub const MAX_ITEMS: usize = 40;

/// A start or end time as written in the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamp {
    Utc(NaiveDateTime),
    Zoned(NaiveDateTime, chrono_tz::Tz),
    /// No zone: the device's local time.
    Floating(NaiveDateTime),
    Date(NaiveDate),
}

impl Stamp {
    fn naive(self) -> NaiveDateTime {
        match self {
            Stamp::Utc(t) | Stamp::Zoned(t, _) | Stamp::Floating(t) => t,
            Stamp::Date(d) => d.and_time(NaiveTime::MIN),
        }
    }

    fn with_naive(self, t: NaiveDateTime) -> Stamp {
        match self {
            Stamp::Utc(_) => Stamp::Utc(t),
            Stamp::Zoned(_, tz) => Stamp::Zoned(t, tz),
            Stamp::Floating(_) => Stamp::Floating(t),
            Stamp::Date(_) => Stamp::Date(t.date()),
        }
    }

    /// Local wall time on the device. `to_local` maps a UTC instant to local time.
    fn local(self, to_local: &dyn Fn(i64) -> NaiveDateTime) -> NaiveDateTime {
        match self {
            Stamp::Utc(t) => to_local(t.and_utc().timestamp()),
            Stamp::Zoned(t, tz) => match tz.from_local_datetime(&t).earliest() {
                Some(dt) => to_local(dt.timestamp()),
                // Inside a DST gap: shift forward an hour like most calendars do.
                None => tz
                    .from_local_datetime(&(t + chrono::Duration::hours(1)))
                    .earliest()
                    .map(|dt| to_local(dt.timestamp()))
                    .unwrap_or(t),
            },
            Stamp::Floating(t) => t,
            Stamp::Date(d) => d.and_time(NaiveTime::MIN),
        }
    }

    fn is_date(self) -> bool {
        matches!(self, Stamp::Date(_))
    }
}

#[derive(Debug, Clone, Default)]
struct Rule {
    freq: String,
    interval: u32,
    count: Option<u32>,
    until: Option<Stamp>,
    /// (ordinal, weekday): ordinal 0 = every such weekday.
    by_day: Vec<(i32, Weekday)>,
    by_month_day: Vec<i32>,
}

#[derive(Debug, Clone, Default)]
struct Event {
    uid: String,
    summary: String,
    location: String,
    start: Option<Stamp>,
    end: Option<Stamp>,
    duration: Option<chrono::Duration>,
    rule: Option<Rule>,
    exdates: Vec<Stamp>,
    recurrence_id: Option<Stamp>,
    cancelled: bool,
}

/// One occurrence in local time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    pub title: String,
    pub location: String,
}

/// Unfolds continuation lines (RFC 5545 §3.1).
fn unfold(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        out.push(line.to_string());
    }
    out
}

/// Splits `NAME;P1=a;P2="b:c":value` into (NAME, params, value).
fn split_prop(line: &str) -> Option<(String, Vec<(String, String)>, String)> {
    let mut in_quotes = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    Some((name, params, value.to_string()))
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push(' '),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Common Windows zone names found in Outlook/Exchange feeds.
fn windows_zone(name: &str) -> Option<chrono_tz::Tz> {
    use chrono_tz::Tz::*;
    Some(match name {
        "Eastern Standard Time" | "US Eastern Standard Time" => America__New_York,
        "Central Standard Time" => America__Chicago,
        "Mountain Standard Time" => America__Denver,
        "US Mountain Standard Time" => America__Phoenix,
        "Pacific Standard Time" => America__Los_Angeles,
        "Alaskan Standard Time" => America__Anchorage,
        "Hawaiian Standard Time" => Pacific__Honolulu,
        "GMT Standard Time" => Europe__London,
        "W. Europe Standard Time" => Europe__Berlin,
        "Romance Standard Time" => Europe__Paris,
        "Central Europe Standard Time" => Europe__Budapest,
        "India Standard Time" => Asia__Kolkata,
        "Tokyo Standard Time" => Asia__Tokyo,
        "China Standard Time" => Asia__Shanghai,
        "AUS Eastern Standard Time" => Australia__Sydney,
        "UTC" | "Coordinated Universal Time" => UTC,
        _ => return None,
    })
}

fn parse_zone(tzid: &str) -> Option<chrono_tz::Tz> {
    // Some feeds prefix the id with a path, e.g. "/mozilla.org/20050126_1/America/New_York".
    let id = tzid.trim();
    id.parse::<chrono_tz::Tz>()
        .ok()
        .or_else(|| windows_zone(id))
        .or_else(|| {
            let parts: Vec<&str> = id.split('/').filter(|p| !p.is_empty()).collect();
            (2..=3)
                .filter(|n| parts.len() >= *n)
                .find_map(|n| parts[parts.len() - n..].join("/").parse().ok())
        })
}

fn parse_stamp(value: &str, params: &[(String, String)]) -> Option<Stamp> {
    let value = value.trim();
    let is_date = params.iter().any(|(k, v)| k == "VALUE" && v.eq_ignore_ascii_case("DATE")) || value.len() == 8;
    if is_date {
        return NaiveDate::parse_from_str(value.get(..8)?, "%Y%m%d").ok().map(Stamp::Date);
    }
    let (body, utc) = match value.strip_suffix('Z') {
        Some(b) => (b, true),
        None => (value, false),
    };
    let t = NaiveDateTime::parse_from_str(body.get(..15)?, "%Y%m%dT%H%M%S").ok()?;
    if utc {
        return Some(Stamp::Utc(t));
    }
    let tz = params.iter().find(|(k, _)| k == "TZID").and_then(|(_, v)| parse_zone(v));
    Some(match tz {
        Some(tz) => Stamp::Zoned(t, tz),
        None => Stamp::Floating(t),
    })
}

/// `PT1H30M`, `P1D`, `-PT15M`.
fn parse_duration(v: &str) -> Option<chrono::Duration> {
    let v = v.trim();
    let (neg, v) = match v.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    let v = v.strip_prefix('P')?;
    let mut total = 0i64;
    let mut num = String::new();
    let mut in_time = false;
    for c in v.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            unit => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                total += n * match (unit, in_time) {
                    ('W', _) => 7 * 86_400,
                    ('D', _) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    Some(chrono::Duration::seconds(if neg { -total } else { total }))
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

fn parse_rule(v: &str) -> Option<Rule> {
    let mut rule = Rule { interval: 1, ..Default::default() };
    for part in v.split(';') {
        let Some((k, val)) = part.split_once('=') else { continue };
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => rule.freq = val.trim().to_ascii_uppercase(),
            "INTERVAL" => rule.interval = val.trim().parse().unwrap_or(1).max(1),
            "COUNT" => rule.count = val.trim().parse().ok(),
            "UNTIL" => rule.until = parse_stamp(val, &[]),
            "BYDAY" => {
                rule.by_day = val
                    .split(',')
                    .filter_map(|d| {
                        let d = d.trim().to_ascii_uppercase();
                        let split = d.len().checked_sub(2)?;
                        let wd = parse_weekday(&d[split..])?;
                        let ord = if split == 0 { 0 } else { d[..split].parse().ok()? };
                        Some((ord, wd))
                    })
                    .collect()
            }
            "BYMONTHDAY" => rule.by_month_day = val.split(',').filter_map(|d| d.trim().parse().ok()).collect(),
            _ => {}
        }
    }
    matches!(rule.freq.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY").then_some(rule)
}

fn parse_events(raw: &str) -> Vec<Event> {
    let mut events = Vec::new();
    let mut cur: Option<Event> = None;
    // Skip nested blocks inside a VEVENT (VALARM) so their properties don't leak in.
    let mut nested = 0u32;
    for line in unfold(raw) {
        let upper = line.trim().to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            cur = Some(Event::default());
            nested = 0;
            continue;
        }
        if upper == "END:VEVENT" {
            if let Some(ev) = cur.take() {
                if ev.start.is_some() {
                    events.push(ev);
                }
            }
            continue;
        }
        let Some(ev) = cur.as_mut() else { continue };
        if upper.starts_with("BEGIN:") {
            nested += 1;
            continue;
        }
        if upper.starts_with("END:") {
            nested = nested.saturating_sub(1);
            continue;
        }
        if nested > 0 {
            continue;
        }
        let Some((name, params, value)) = split_prop(&line) else { continue };
        match name.as_str() {
            "UID" => ev.uid = value.trim().to_string(),
            "SUMMARY" => ev.summary = unescape(&value),
            "LOCATION" => ev.location = unescape(&value),
            "DTSTART" => ev.start = parse_stamp(&value, &params),
            "DTEND" => ev.end = parse_stamp(&value, &params),
            "DURATION" => ev.duration = parse_duration(&value),
            "RRULE" => ev.rule = parse_rule(&value),
            "EXDATE" => ev.exdates.extend(value.split(',').filter_map(|v| parse_stamp(v, &params))),
            "RECURRENCE-ID" => ev.recurrence_id = parse_stamp(&value, &params),
            "STATUS" => ev.cancelled = value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }
    events
}

/// The `n`th (1-based; negative counts from the end) `wd` of a month.
fn nth_weekday(year: i32, month: u32, wd: Weekday, n: i32) -> Option<NaiveDate> {
    if n > 0 {
        NaiveDate::from_weekday_of_month_opt(year, month, wd, n as u8)
    } else {
        let next_month = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, month + 1, 1) }?;
        let last = next_month.pred_opt()?;
        let back = (last.weekday().num_days_from_monday() + 7 - wd.num_days_from_monday()) % 7;
        let date = last - chrono::Duration::days(back as i64 + 7 * (-n as i64 - 1));
        (date.month() == month).then_some(date)
    }
}

fn add_months(d: NaiveDate, months: i32) -> (i32, u32) {
    let total = d.year() * 12 + d.month0() as i32 + months;
    (total.div_euclid(12), total.rem_euclid(12) as u32 + 1)
}

/// Occurrence start times (in the event's own wall time) of a recurring event, in order,
/// from DTSTART until `limit` (also in wall time).
fn expand(start: NaiveDateTime, rule: &Rule, until: Option<NaiveDateTime>, limit: NaiveDateTime) -> Vec<NaiveDateTime> {
    const MAX_STEPS: u32 = 20_000;
    let time = start.time();
    let mut out = Vec::new();
    let mut emitted = 0u32;
    let stop = |t: NaiveDateTime, emitted: u32| {
        t > limit || until.is_some_and(|u| t > u) || rule.count.is_some_and(|c| emitted >= c)
    };
    let interval = rule.interval.max(1) as i64;

    // Without COUNT, daily/weekly rules can skip whole periods that end before `limit`'s week.
    let mut period: i64 = 0;
    if rule.count.is_none() {
        let days = (limit.date() - start.date()).num_days() - 14;
        if days > 0 {
            period = match rule.freq.as_str() {
                "DAILY" => days / interval,
                "WEEKLY" => days / (7 * interval),
                _ => 0,
            };
        }
    }

    for _ in 0..MAX_STEPS {
        let mut batch: Vec<NaiveDate> = match rule.freq.as_str() {
            "DAILY" => vec![start.date() + chrono::Duration::days(period * interval)],
            "WEEKLY" => {
                let week_start = start.date() - chrono::Duration::days(start.weekday().num_days_from_monday() as i64)
                    + chrono::Duration::days(7 * period * interval);
                if rule.by_day.is_empty() {
                    vec![start.date() + chrono::Duration::days(7 * period * interval)]
                } else {
                    rule.by_day
                        .iter()
                        .map(|(_, wd)| week_start + chrono::Duration::days(wd.num_days_from_monday() as i64))
                        .collect()
                }
            }
            "MONTHLY" => {
                let (y, m) = add_months(start.date(), (period * interval) as i32);
                if !rule.by_day.is_empty() {
                    rule.by_day
                        .iter()
                        .flat_map(|&(n, wd)| {
                            if n == 0 {
                                (1..=5).filter_map(|k| nth_weekday(y, m, wd, k)).collect::<Vec<_>>()
                            } else {
                                nth_weekday(y, m, wd, n).into_iter().collect()
                            }
                        })
                        .collect()
                } else {
                    let days = if rule.by_month_day.is_empty() { vec![start.day() as i32] } else { rule.by_month_day.clone() };
                    days.iter()
                        .filter_map(|&d| {
                            if d > 0 {
                                NaiveDate::from_ymd_opt(y, m, d as u32)
                            } else {
                                let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                                NaiveDate::from_ymd_opt(ny, nm, 1)?.checked_sub_signed(chrono::Duration::days(-d as i64))
                            }
                        })
                        .collect()
                }
            }
            "YEARLY" => {
                let y = start.year() + (period * interval) as i32;
                NaiveDate::from_ymd_opt(y, start.month(), start.day()).into_iter().collect()
            }
            _ => return out,
        };
        batch.sort();
        batch.dedup();
        for d in batch {
            let t = d.and_time(time);
            if t < start {
                continue;
            }
            if stop(t, emitted) {
                return out;
            }
            emitted += 1;
            out.push(t);
        }
        period += 1;
        // A whole period past the limit means nothing later can match either.
        if start.date() + chrono::Duration::days(period * interval) > limit.date() + chrono::Duration::days(400) {
            return out;
        }
    }
    out
}

/// Occurrences overlapping `[from, to)` (local wall time), sorted by start.
pub fn occurrences(raw: &str, from: NaiveDateTime, to: NaiveDateTime, to_local: &dyn Fn(i64) -> NaiveDateTime) -> Vec<Occurrence> {
    let events = parse_events(raw);
    // Occurrences moved or cancelled individually (RECURRENCE-ID), keyed by UID + local start.
    let overridden: HashSet<(String, NaiveDateTime)> = events
        .iter()
        .filter_map(|e| Some((e.uid.clone(), e.recurrence_id?.local(to_local))))
        .collect();

    let mut out = Vec::new();
    let mut seen: HashMap<(String, NaiveDateTime), ()> = HashMap::new();
    for ev in &events {
        if ev.cancelled {
            continue;
        }
        let Some(start) = ev.start else { continue };
        let all_day = start.is_date();
        let length = match (ev.end, ev.duration) {
            (Some(end), _) => end.naive() - start.naive(),
            (None, Some(d)) => d,
            (None, None) if all_day => chrono::Duration::days(1),
            (None, None) => chrono::Duration::zero(),
        }
        .max(chrono::Duration::zero());

        let starts: Vec<Stamp> = match (&ev.rule, ev.recurrence_id) {
            (Some(rule), None) => {
                // Wall-time limit in the event's zone: the window end plus a day of slack.
                let limit = to + chrono::Duration::days(1);
                let until = rule.until.map(|u| match (u, start) {
                    (Stamp::Utc(_), Stamp::Zoned(_, tz)) => {
                        let local = tz.from_utc_datetime(&u.naive());
                        local.naive_local()
                    }
                    (Stamp::Date(d), _) => d.and_hms_opt(23, 59, 59).unwrap_or(d.and_time(NaiveTime::MIN)),
                    _ => u.naive(),
                });
                let exdates: HashSet<NaiveDateTime> = ev.exdates.iter().map(|x| x.local(to_local)).collect();
                expand(start.naive(), rule, until, limit)
                    .into_iter()
                    .map(|t| start.with_naive(t))
                    .filter(|s| !exdates.contains(&s.local(to_local)))
                    .filter(|s| !overridden.contains(&(ev.uid.clone(), s.local(to_local))))
                    .collect()
            }
            _ => vec![start],
        };

        for s in starts {
            let local_start = s.local(to_local);
            let local_end = if all_day { local_start + length } else { s.with_naive(s.naive() + length).local(to_local) };
            let overlaps = local_start < to && (local_end > from || (local_end == local_start && local_start >= from));
            if !overlaps {
                continue;
            }
            if seen.insert((ev.uid.clone(), local_start), ()).is_some() && !ev.uid.is_empty() {
                continue;
            }
            out.push(Occurrence {
                start: local_start,
                end: local_end,
                all_day,
                title: if ev.summary.is_empty() { "Busy".into() } else { ev.summary.clone() },
                location: ev.location.clone(),
            });
        }
    }
    out.sort_by(|a, b| (a.start, !a.all_day, &a.title).cmp(&(b.start, !b.all_day, &b.title)));
    out
}

fn clock_label(t: NaiveDateTime) -> String {
    let h = match t.hour() % 12 {
        0 => 12,
        h => h,
    };
    format!("{h}:{:02} {}", t.minute(), if t.hour() < 12 { "AM" } else { "PM" })
}

fn duration_label(d: chrono::Duration) -> String {
    let mins = d.num_minutes();
    match (mins / 60, mins % 60) {
        (0, 0) => String::new(),
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (day - today).num_days() {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        _ => day.format("%a, %b %-d").to_string(),
    }
}

/// Agenda rows for the Calendar screen: events from `now` (ongoing ones included) through
/// the end of the window, one row per day an all-day or multi-day event covers.
pub fn agenda(occ: &[Occurrence], now: NaiveDateTime) -> Vec<AgendaItem> {
    let today = now.date();
    let mut rows: Vec<(NaiveDateTime, AgendaItem)> = Vec::new();
    for o in occ {
        if o.all_day {
            let mut day = o.start.date().max(today);
            let last = (o.end - chrono::Duration::seconds(1)).date().max(o.start.date());
            while day <= last && (day - today).num_days() < WINDOW_DAYS {
                rows.push((
                    day.and_time(NaiveTime::MIN),
                    AgendaItem {
                        time: "All day".into(),
                        title: o.title.clone(),
                        location: o.location.clone(),
                        day: day_label(day, today),
                        duration: String::new(),
                    },
                ));
                match day.succ_opt() {
                    Some(next) => day = next,
                    None => break,
                }
            }
            continue;
        }
        if o.end <= now && o.end != o.start {
            continue;
        }
        if o.end == o.start && o.start < now {
            continue;
        }
        let shown = o.start.max(today.and_time(NaiveTime::MIN));
        rows.push((
            o.start,
            AgendaItem {
                time: if o.start < shown { "Ongoing".into() } else { clock_label(o.start) },
                title: o.title.clone(),
                location: o.location.clone(),
                day: day_label(shown.date(), today),
                duration: duration_label(o.end - o.start),
            },
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.into_iter().map(|(_, r)| r).take(MAX_ITEMS).collect()
}

/// Next timed event today that hasn't started yet (or starts this minute).
pub fn next_today(occ: &[Occurrence], now: NaiveDateTime) -> Option<AgendaItem> {
    let now_min = now.with_second(0).unwrap_or(now);
    occ.iter()
        .filter(|o| !o.all_day && o.start.date() == now.date() && o.start >= now_min)
        .min_by_key(|o| o.start)
        .map(|o| AgendaItem {
            time: clock_label(o.start),
            title: o.title.clone(),
            location: o.location.clone(),
            day: "Today".into(),
            duration: duration_label(o.end - o.start),
        })
}

/// `webcal://` links are plain HTTPS feeds.
pub fn normalize_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let url = if let Some(rest) = raw.strip_prefix("webcal://").or_else(|| raw.strip_prefix("webcals://")) {
        format!("https://{rest}")
    } else {
        raw.to_string()
    };
    let parsed = url::Url::parse(&url).ok()?;
    matches!(parsed.scheme(), "https" | "http").then_some(url)
}

/// Downloads a feed (capped at `MAX_FEED_BYTES`).
pub async fn fetch(http: &reqwest::Client, url: &str) -> Result<String, String> {
    let mut resp = http
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Calendar unreachable ({e})"))?;
    if !resp.status().is_success() {
        return Err(format!("Calendar link returned HTTP {}", resp.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > MAX_FEED_BYTES {
            return Err("Calendar feed is too large (over 4 MB)".into());
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    if !text.contains("BEGIN:VCALENDAR") {
        return Err("That link isn't an iCalendar (.ics) feed".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    /// Device zone for tests: US Central (UTC-6 in November).
    fn central(ts: i64) -> NaiveDateTime {
        chrono_tz::America::Chicago.timestamp_opt(ts, 0).unwrap().naive_local()
    }

    fn titles(occ: &[Occurrence]) -> Vec<String> {
        occ.iter().map(|o| format!("{} {}", o.start.format("%a %H:%M"), o.title)).collect()
    }

    const FEED: &str = "BEGIN:VCALENDAR\r
VERSION:2.0\r
BEGIN:VEVENT\r
UID:utc-1\r
SUMMARY:Standup in UTC\r
DTSTART:20261125T150000Z\r
DTEND:20261125T151500Z\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:ny-1\r
SUMMARY:Dentist\\, downtown\r
LOCATION:12 Main St\r
DTSTART;TZID=America/New_York:20261126T100000\r
DTEND;TZID=America/New_York:20261126T110000\r
BEGIN:VALARM\r
SUMMARY:Alarm text that must be ignored\r
END:VALARM\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:allday-1\r
SUMMARY:Thanksgiving\r
DTSTART;VALUE=DATE:20261126\r
DTEND;VALUE=DATE:20261127\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:weekly-1\r
SUMMARY:Gym\r
DTSTART;TZID=America/Chicago:20260105T070000\r
DURATION:PT1H\r
RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR\r
EXDATE;TZID=America/Chicago:20261127T070000\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:weekly-1\r
RECURRENCE-ID;TZID=America/Chicago:20261130T070000\r
SUMMARY:Gym (late)\r
DTSTART;TZID=America/Chicago:20261130T180000\r
DTEND;TZID=America/Chicago:20261130T190000\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:cancel-1\r
SUMMARY:Cancelled thing\r
STATUS:CANCELLED\r
DTSTART:20261125T200000Z\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:long-\r
 folded\r
SUMMARY:A very long title that was \r
 folded across lines\r
DTSTART:20261128T180000\r
DTEND:20261128T193000\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn lists_the_week_in_local_time() {
        let occ = occurrences(FEED, dt("2026-11-25 00:00"), dt("2026-12-02 00:00"), &central);
        assert_eq!(
            titles(&occ),
            vec![
                "Wed 07:00 Gym",
                "Wed 09:00 Standup in UTC",
                "Thu 00:00 Thanksgiving",
                "Thu 09:00 Dentist, downtown",
                "Sat 18:00 A very long title that was folded across lines",
                "Mon 18:00 Gym (late)",
            ],
            "UTC and New York times convert to Central; Friday's gym is excluded; Monday's moved"
        );
        let dentist = occ.iter().find(|o| o.title.starts_with("Dentist")).unwrap();
        assert_eq!(dentist.location, "12 Main St");
        assert_eq!(dentist.end - dentist.start, chrono::Duration::hours(1));
    }

    #[test]
    fn agenda_rows_and_next_event() {
        let occ = occurrences(FEED, dt("2026-11-25 00:00"), dt("2026-12-02 00:00"), &central);
        let now = dt("2026-11-25 08:30");
        let rows = agenda(&occ, now);
        let summary: Vec<(String, String, String)> =
            rows.iter().map(|r| (r.day.clone(), r.time.clone(), r.title.clone())).collect();
        assert_eq!(summary[0], ("Today".into(), "9:00 AM".into(), "Standup in UTC".into()), "past gym is dropped");
        assert_eq!(summary[1], ("Tomorrow".into(), "All day".into(), "Thanksgiving".into()));
        assert_eq!(summary[2].2, "Dentist, downtown");
        assert_eq!(rows[0].duration, "15m");
        assert_eq!(summary.last().unwrap().0, "Mon, Nov 30");

        assert_eq!(next_today(&occ, now).unwrap().title, "Standup in UTC");
        assert_eq!(next_today(&occ, dt("2026-11-25 09:00")).unwrap().title, "Standup in UTC", "starting now counts");
        assert!(next_today(&occ, dt("2026-11-25 10:00")).is_none());
    }

    #[test]
    fn monthly_and_counted_rules() {
        let feed = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:m\nSUMMARY:Book club\nDTSTART:20260101T190000\n\
RRULE:FREQ=MONTHLY;BYDAY=-1TH\nEND:VEVENT\nBEGIN:VEVENT\nUID:c\nSUMMARY:Course\nDTSTART:20261120T120000\n\
RRULE:FREQ=DAILY;COUNT=8\nEND:VEVENT\nBEGIN:VEVENT\nUID:u\nSUMMARY:Ended\nDTSTART:20261101T080000\n\
RRULE:FREQ=DAILY;UNTIL=20261124T235959Z\nEND:VEVENT\nEND:VCALENDAR\n";
        let occ = occurrences(feed, dt("2026-11-25 00:00"), dt("2026-12-02 00:00"), &central);
        assert_eq!(
            titles(&occ),
            vec!["Wed 12:00 Course", "Thu 12:00 Course", "Thu 19:00 Book club", "Fri 12:00 Course"],
            "last Thursday of November; the 8-day course ends Friday; the UNTIL rule is over"
        );
    }

    #[test]
    fn daily_rule_from_years_ago_is_cheap_and_correct() {
        let feed = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:d\nSUMMARY:Pills\nDTSTART:20100101T080000\n\
RRULE:FREQ=DAILY;INTERVAL=2\nEND:VEVENT\nEND:VCALENDAR\n";
        let occ = occurrences(feed, dt("2026-11-25 00:00"), dt("2026-11-29 00:00"), &central);
        // 2010-01-01 + 2k days: 2026-11-25 is day 6172 (even), so Wed and Fri.
        assert_eq!(titles(&occ), vec!["Wed 08:00 Pills", "Fri 08:00 Pills"]);
    }

    #[test]
    fn parses_durations_zones_and_urls() {
        assert_eq!(parse_duration("PT1H30M"), Some(chrono::Duration::minutes(90)));
        assert_eq!(parse_duration("P1D"), Some(chrono::Duration::days(1)));
        assert_eq!(parse_zone("Eastern Standard Time"), Some(chrono_tz::America::New_York));
        assert_eq!(parse_zone("/mozilla.org/20050126_1/America/New_York"), Some(chrono_tz::America::New_York));
        assert_eq!(normalize_url(" webcal://p01.icloud.com/x.ics "), Some("https://p01.icloud.com/x.ics".into()));
        assert_eq!(normalize_url("ftp://x"), None);
        assert_eq!(normalize_url("not a url"), None);
    }
}
