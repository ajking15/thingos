//! Local time and date text for the clock card, top bar and StandBy.
//!
//! Uses the system time zone (`/etc/localtime` on the device, set by onboarding / timedatectl).

use chrono::{Datelike, NaiveDateTime, Timelike};
use superbird_protocol::AgendaItem;

/// "10:42" (12-hour, no AM/PM, as in the prototype) or "22:42" with `h24`.
pub fn time_text(now: &NaiveDateTime, h24: bool) -> String {
    if h24 {
        format!("{:02}:{:02}", now.hour(), now.minute())
    } else {
        let h = match now.hour() % 12 {
            0 => 12,
            h => h,
        };
        format!("{h}:{:02}", now.minute())
    }
}

/// "Wed, Nov 25".
pub fn date_text(now: &NaiveDateTime) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {} {}",
        DAYS[now.weekday().num_days_from_monday() as usize],
        MONTHS[now.month0() as usize],
        now.day()
    )
}

/// Clock card subtitle: the date, plus the next agenda item when there is one.
pub fn date_line(now: &NaiveDateTime, next: Option<&AgendaItem>) -> String {
    match next {
        Some(item) => format!("{} · Next: {} {}", date_text(now), item.title, item.time),
        None => date_text(now),
    }
}

/// Current local time that follows time-zone changes without a restart.
///
/// chrono's `Local` only reloads the zone when the `/etc/localtime` symlink's own mtime
/// changes. On the device that symlink is fixed and systemd-timedated re-points
/// `/var/lib/timezone/localtime` behind it, so `Local` would stay on the old zone. glibc's
/// `tzset()` (with `TZ` unset) re-reads `/etc/localtime` when the file it resolves to changes,
/// so the offset comes from `tzset` + `localtime_r` instead. No environment is modified.
pub fn now_local() -> NaiveDateTime {
    // POSIX; present in glibc and macOS libc, but not exported by the `libc` crate everywhere.
    extern "C" {
        fn tzset();
    }
    let now = chrono::Utc::now();
    let secs = now.timestamp() as libc::time_t;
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


/// `SUPERBIRD_CLOCK_24H=1` switches to 24-hour time.
pub fn use_24h() -> bool {
    matches!(std::env::var("SUPERBIRD_CLOCK_24H").as_deref(), Ok("1" | "true"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn local_time_matches_the_system_zone() {
        let ours = now_local();
        let chrono_local = chrono::Local::now().naive_local();
        let drift = (ours - chrono_local).num_seconds().abs();
        assert!(drift <= 2, "offset disagrees with the system zone by {drift}s");
    }

    #[test]
    fn formats_12h_and_24h() {
        assert_eq!(time_text(&at(10, 42), false), "10:42");
        assert_eq!(time_text(&at(0, 5), false), "12:05");
        assert_eq!(time_text(&at(12, 0), false), "12:00");
        assert_eq!(time_text(&at(22, 7), false), "10:07");
        assert_eq!(time_text(&at(22, 7), true), "22:07");
        assert_eq!(time_text(&at(0, 5), true), "00:05");
    }

    #[test]
    fn date_line_includes_next_event() {
        assert_eq!(date_text(&at(9, 0)), "Wed, Nov 25");
        let item = AgendaItem {
            time: "2:00 PM".into(),
            title: "Design Review".into(),
            location: String::new(),
            day: "Today".into(),
            duration: "30m".into(),
        };
        assert_eq!(date_line(&at(9, 0), Some(&item)), "Wed, Nov 25 · Next: Design Review 2:00 PM");
        assert_eq!(date_line(&at(9, 0), None), "Wed, Nov 25");
    }
}
