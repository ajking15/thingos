//! Rough location from the device's public IP, used only during first-boot setup to suggest
//! the time zone and weather city. The user confirms the suggestion on the device (dial click)
//! or changes it on the setup page, so setup never depends on the phone being able to open
//! a page served by the device (an iPhone may not reach clients of its own hotspot).
//!
//! One HTTPS request to `https://ipapi.co/json/` (override with `SUPERBIRD_GEOIP_URL`) once the
//! device is online. Over a phone's hotspot the IP is the carrier's, which can place the device
//! a city or more away; the time zone is usually right.

use std::time::Duration;

use serde_json::Value;

const DEFAULT_URL: &str = "https://ipapi.co/json/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    /// IANA zone, e.g. "America/Chicago".
    pub timezone: String,
    pub city: String,
    pub region: String,
    /// ISO 3166 alpha-2, e.g. "US".
    pub country: String,
}

impl Detected {
    /// "Chicago, Illinois" (region left out when it repeats the city or is missing).
    pub fn place(&self) -> String {
        if self.region.is_empty() || self.region.eq_ignore_ascii_case(&self.city) {
            self.city.clone()
        } else {
            format!("{}, {}", self.city, self.region)
        }
    }

    /// Weather units for the country: Fahrenheit where it's the everyday scale.
    pub fn units(&self) -> &'static str {
        match self.country.to_ascii_uppercase().as_str() {
            "US" | "LR" | "MM" | "BS" | "BZ" | "KY" | "PW" | "FM" | "MH" => "F",
            _ => "C",
        }
    }
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string()
}

/// Accepts ipapi.co (`timezone: "America/Chicago"`) and ipwho.is (`timezone: { id }`) replies.
pub fn parse(v: &Value) -> Option<Detected> {
    if v.get("error").and_then(Value::as_bool) == Some(true) || v.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let timezone = match v.get("timezone") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(obj @ Value::Object(_)) => text(obj, "id"),
        _ => String::new(),
    };
    let city = text(v, "city");
    if city.is_empty() || !crate::onboarding::valid_timezone(&timezone) {
        return None;
    }
    Some(Detected {
        timezone,
        city,
        region: text(v, "region"),
        country: text(v, "country_code"),
    })
}

/// Looks the device's location up once. `None` on any failure (offline, rate-limited, odd reply).
pub async fn detect() -> Option<Detected> {
    let url = std::env::var("SUPERBIRD_GEOIP_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_URL.into());
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("ThingOS/0.1 (+https://github.com/ajking15/thingos)")
        .build()
        .ok()?;
    let v: Value = http.get(&url).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
    parse(&v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ipapi_and_ipwhois_replies() {
        let ipapi = json!({"city": "Chicago", "region": "Illinois", "country_code": "US", "timezone": "America/Chicago"});
        let d = parse(&ipapi).unwrap();
        assert_eq!((d.timezone.as_str(), d.place(), d.units()), ("America/Chicago", "Chicago, Illinois".into(), "F"));

        let ipwho = json!({"success": true, "city": "Berlin", "region": "Berlin", "country_code": "DE", "timezone": {"id": "Europe/Berlin"}});
        let d = parse(&ipwho).unwrap();
        assert_eq!((d.timezone.as_str(), d.place(), d.units()), ("Europe/Berlin", "Berlin".into(), "C"));
    }

    #[test]
    fn rejects_errors_and_unusable_replies() {
        assert_eq!(parse(&json!({"error": true, "reason": "RateLimited"})), None);
        assert_eq!(parse(&json!({"success": false})), None);
        assert_eq!(parse(&json!({"city": "Chicago", "timezone": ""})), None);
        assert_eq!(parse(&json!({"city": "", "timezone": "America/Chicago"})), None);
        assert_eq!(parse(&json!({"city": "X", "timezone": "../../etc/passwd"})), None);
    }
}
