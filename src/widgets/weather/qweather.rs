//! Optional QWeather answers, with the user's own key. Only hosts under
//! `*.qweatherapi.com` are asked, redirects are refused, and a local monthly
//! counter keeps calls under the free tier's 5000.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::sky::Sky;
use super::{DAYS, DayAhead, HourAhead, Report, Trouble, describe, number, parse_day, text};
use crate::net::Net;
use crate::net::url_encode;

/// Free tier calls per calendar month.
const MONTHLY_LIMIT: u32 = 5000;

/// The host part of a QWeather API address, or `None` when it is not under
/// `qweatherapi.com` (a custom host is allowed, nothing else).
pub fn clean_host(input: &str) -> Option<String> {
    let h = input.trim();
    let h = h.strip_prefix("https://").or_else(|| h.strip_prefix("http://")).unwrap_or(h);
    let h = h.split('/').next()?.trim();
    let lower = h.to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 253 || lower.contains("..") || lower.starts_with('.') {
        return None;
    }
    if !lower.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return None;
    }
    let suffix = ".qweatherapi.com";
    (lower.ends_with(suffix) && lower.len() > suffix.len()).then_some(lower)
}

fn key_file() -> PathBuf {
    crate::config::data_dir().join("qweather.key")
}

const SEALED: &[u8] = b"sealed:";

/// Keeps the key sealed for this Windows account, never in config.toml.
pub fn save_key(key: &str) -> std::io::Result<()> {
    let path = key_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = key.trim().as_bytes();
    let sealed = crate::clipboard::secret::protect(bytes, true).map(|mut s| {
        let mut out = SEALED.to_vec();
        out.append(&mut s);
        out
    });
    let data = sealed.unwrap_or_else(|| bytes.to_vec());
    std::fs::write(path, data)
}

pub fn load_key() -> Option<String> {
    let bytes = std::fs::read(key_file()).ok()?;
    let plain = match bytes.strip_prefix(SEALED) {
        Some(s) => crate::clipboard::secret::protect(s, false)?,
        None => bytes,
    };
    let key = String::from_utf8(plain).ok()?;
    let key = key.trim().to_string();
    (!key.is_empty()).then_some(key)
}

pub fn clear_key() {
    let _ = std::fs::remove_file(key_file());
}

#[derive(Serialize, Deserialize, Default)]
struct Budget {
    month: String,
    count: u32,
}

fn month_now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}", t.wYear, t.wMonth)
}

fn charge(file: &Path, month: &str) -> bool {
    let mut b: Budget = std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if b.month != month {
        b = Budget { month: month.to_string(), count: 0 };
    }
    if b.count >= MONTHLY_LIMIT {
        return false;
    }
    b.count += 1;
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, serde_json::to_vec(&b).unwrap_or_default());
    true
}

fn budget_file() -> PathBuf {
    crate::config::data_dir().join("qweather-budget.json")
}

/// QWeather's icon numbers.
pub fn icon_sky(code: &str) -> (Sky, &'static str) {
    let n: i32 = code.trim().parse().unwrap_or(0);
    match n {
        100 | 150 => (Sky::Clear, k!("Clear sky")),
        101 | 102 | 151 | 152 => (Sky::Partly, k!("Partly cloudy")),
        103 | 104 | 153 | 154 => (Sky::Cloudy, k!("Cloudy")),
        300 | 301 | 350 | 351 => (Sky::Rain, k!("Showers")),
        302 | 303 | 304 => (Sky::Storm, k!("Thunderstorm")),
        305..=318 => (Sky::Rain, k!("Rain")),
        400..=410 | 456 | 457 => (Sky::Snow, k!("Snow")),
        500..=515 => (Sky::Fog, k!("Fog")),
        _ => (Sky::Cloudy, k!("Cloudy")),
    }
}

fn coord(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn condition(text_word: &str, code: &str) -> (Sky, &'static str) {
    if text_word.chars().any(|c| c as u32 >= 0x4e00) {
        describe(text_word)
    } else {
        icon_sky(code)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Place {
    name: String,
    country: String,
    lat: f64,
    lon: f64,
}

fn parse_places(v: &Value, asked: &str) -> Vec<Place> {
    let Some(list) = v.get("location").or_else(|| v.get("locations")).and_then(Value::as_array) else {
        return Vec::new();
    };
    let q = asked.trim().to_lowercase();
    let mut out: Vec<Place> = list
        .iter()
        .filter_map(|item| {
            let name = item.get("name").or_else(|| item.get("city")).and_then(Value::as_str)?.trim().to_string();
            let lat = coord(item, "lat")?;
            let lon = coord(item, "lon")?;
            let country = item
                .get("countryCode")
                .or_else(|| item.get("country_code"))
                .and_then(Value::as_str)
                .or_else(|| item.get("country").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_uppercase();
            let country = if country.len() == 2 { country } else { String::new() };
            (!name.is_empty()).then_some(Place { name, country, lat, lon })
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase() != q);
    out
}

fn parse_current(v: &Value) -> Option<(f32, f32, bool, Sky, &'static str)> {
    let c = v.get("current").unwrap_or(v);
    let now = number(c.get("temperature").or_else(|| c.get("temp")))?;
    let feels = number(c.get("apparentTemperature").or_else(|| c.get("feelsLike")).or_else(|| c.get("feelst"))).unwrap_or(now);
    let is_day = match c.get("isDay").or_else(|| c.get("is_day")) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(1.0) != 0.0,
        Some(Value::String(s)) => s != "0" && !s.eq_ignore_ascii_case("false"),
        _ => true,
    };
    let code = c.get("icon").or_else(|| c.get("weatherCode")).or_else(|| c.get("code")).map(value_text).unwrap_or_default();
    let word = text(c, "text").to_string();
    let (sky, words) = condition(&word, &code);
    Some((now, feels, is_day, sky, words))
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn parse_days(v: &Value) -> Vec<DayAhead> {
    let Some(list) = v.get("daily").or_else(|| v.get("forecast")).or_else(|| v.get("days")).and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|d| {
            let date = text(d, "fxDate");
            let date = if date.is_empty() { text(d, "date") } else { date };
            let day = parse_day(date)?;
            let high = number(d.get("tempMax").or_else(|| d.get("temperatureMax")).or_else(|| d.get("max")))?;
            let low = number(d.get("tempMin").or_else(|| d.get("temperatureMin")).or_else(|| d.get("min"))).unwrap_or(high);
            let (high, low) = if low > high { (low, high) } else { (high, low) };
            let word = text(d, "textDay");
            let word = if word.is_empty() { text(d, "text") } else { word };
            let code = d.get("iconDay").or_else(|| d.get("icon")).or_else(|| d.get("code")).map(value_text).unwrap_or_default();
            let (sky, _) = condition(word, &code);
            Some(DayAhead { day, sky, high, low })
        })
        .take(DAYS + 1)
        .collect()
}

fn parse_hours(v: &Value) -> Vec<HourAhead> {
    let Some(list) = v.get("hourly").or_else(|| v.get("hours")).and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|h| {
            let at = text(h, "fxTime");
            let at = if at.is_empty() { text(h, "time") } else { at };
            let temp = number(h.get("temp").or_else(|| h.get("temperature")))?;
            let code = h.get("icon").or_else(|| h.get("code")).map(value_text).unwrap_or_default();
            let (sky, _) = icon_sky(&code);
            Some(HourAhead { at: at.to_string(), temp, sky })
        })
        .take(24)
        .collect()
}

fn api_headers(key: &str) -> [(&'static str, String); 1] {
    [("X-QW-Api-Key", key.to_string())]
}

fn get(net: &Net, url: &str, key: &str) -> Result<Option<Value>, Trouble> {
    let header = api_headers(key);
    let headers: Vec<(&str, &str)> = header.iter().map(|(k, v)| (*k, v.as_str())).collect();
    net.json_with(url, &headers).map_err(|_| Trouble::Offline)
}

/// Looks a town up with QWeather; uses a no-redirect client and the key from
/// sealed storage.
pub fn look_up(asked: &str, host: &str) -> Result<Report, Trouble> {
    let Some(host) = clean_host(host) else { return Err(Trouble::Offline) };
    let Some(key) = load_key() else { return Err(Trouble::Offline) };
    if !charge(&budget_file(), &month_now()) {
        return Err(Trouble::Offline);
    }
    let net = Net::new_no_redirect().map_err(|_| Trouble::Offline)?;
    let find = format!("https://{host}/geo/v2/city/lookup?location={}&number=5", url_encode(asked.trim()));
    let found = get(&net, &find, &key)?.ok_or(Trouble::Offline)?;
    let places = parse_places(&found, asked);
    let Some(place) = places.into_iter().next() else { return Err(Trouble::NoSuchPlace) };

    let current_url = format!("https://{host}/weather/v1/current/{:.4}/{:.4}", place.lat, place.lon);
    let cv = get(&net, &current_url, &key)?.ok_or(Trouble::Offline)?;
    let (now, feels, is_day, sky, words) = parse_current(&cv).ok_or(Trouble::Offline)?;

    let daily_url = format!("https://{host}/weather/v1/daily/{:.4}/{:.4}?days=7", place.lat, place.lon);
    let dv = get(&net, &daily_url, &key)?;
    let days = dv.as_ref().map(parse_days).unwrap_or_default();
    let hourly_url = format!("https://{host}/weather/v1/hourly/{:.4}/{:.4}?hours=24", place.lat, place.lon);
    let hourly = get(&net, &hourly_url, &key).ok().flatten().as_ref().map(parse_hours).unwrap_or_default();

    Ok(Report {
        place: place.name,
        country: place.country,
        now,
        feels,
        sky,
        words,
        is_day,
        days,
        hourly,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::dates::Day;

    #[test]
    fn only_qweatherapi_hosts_are_allowed() {
        assert_eq!(clean_host("https://abc123.qweatherapi.com/"), Some("abc123.qweatherapi.com".into()));
        assert_eq!(clean_host("ABC.qweatherapi.com"), Some("abc.qweatherapi.com".into()));
        assert_eq!(clean_host("qweatherapi.com"), None, "a bare domain is not a host");
        assert_eq!(clean_host("evil.com"), None);
        assert_eq!(clean_host("abc.qweatherapi.com.evil.com"), None);
        assert_eq!(clean_host("abc.qweatherapi.com@evil.com"), None);
        assert_eq!(clean_host(""), None);
    }

    #[test]
    fn reads_places_current_daily_and_hourly() {
        let places = parse_places(
            &serde_json::json!({ "location": [
                { "name": "长沙市", "country": "CN", "lat": "28.20", "lon": "112.96" }
            ]}),
            "长沙",
        );
        assert_eq!(places[0], Place { name: "长沙市".into(), country: "CN".into(), lat: 28.2, lon: 112.96 });
        let (now, feels, day, sky, _) = parse_current(&serde_json::json!({
            "temperature": 2.6, "apparentTemperature": -1.7, "isDay": false, "icon": "305", "text": "小雨"
        }))
        .unwrap();
        assert_eq!((now, feels, day, sky), (2.6, -1.7, false, Sky::Rain));
        let days = parse_days(&serde_json::json!({ "daily": [
            { "fxDate": "2026-12-18", "tempMax": 4, "tempMin": 0, "iconDay": "400", "textDay": "小雪" }
        ]}));
        assert_eq!(days[0], DayAhead { day: Day { year: 2026, month: 12, day: 18 }, sky: Sky::Snow, high: 4.0, low: 0.0 });
        let hours = parse_hours(&serde_json::json!({ "hourly": [
            { "fxTime": "2026-12-18T10:00", "temp": 3, "icon": "100" }
        ]}));
        assert_eq!(hours[0], HourAhead { at: "2026-12-18T10:00".into(), temp: 3.0, sky: Sky::Clear });
    }

    #[test]
    fn the_monthly_budget_stops_at_the_limit_and_resets() {
        let file = std::env::temp_dir().join(format!("pixelperch-qw-budget-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        for _ in 0..3 {
            assert!(charge(&file, "2026-12"));
        }
        assert!(charge(&file, "2027-01"), "a new month starts again");
        std::fs::write(&file, serde_json::to_vec(&Budget { month: "2026-12".into(), count: MONTHLY_LIMIT }).unwrap()).unwrap();
        assert!(!charge(&file, "2026-12"));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn icons_map_to_pictures() {
        assert_eq!(icon_sky("100").0, Sky::Clear);
        assert_eq!(icon_sky("104").0, Sky::Cloudy);
        assert_eq!(icon_sky("302").0, Sky::Storm);
        assert_eq!(icon_sky("400").0, Sky::Snow);
        assert_eq!(icon_sky("501").0, Sky::Fog);
    }
}
