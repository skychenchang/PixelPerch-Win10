//! Weather answers and the auto-located town, kept in the data folder.
//! Small files, written whole; the newest few answers only.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    DayAhead, Report, Trouble, now_ms, parse_day, sky_from_name, sky_name, words_static,
};
use crate::calendar::dates::Day;
use crate::net::Net;

/// Answers kept on disk; the oldest go first.
const MOST: usize = 24;
/// How long an auto-located town is trusted.
const LOCATE_TTL_MS: u64 = 3 * 60 * 60_000;

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    entries: BTreeMap<String, SavedEntry>,
}

#[derive(Serialize, Deserialize)]
struct SavedEntry {
    at: u64,
    report: SavedReport,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedReport {
    place: String,
    country: String,
    now: f32,
    feels: f32,
    sky: String,
    words: String,
    is_day: bool,
    days: Vec<SavedDay>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedDay {
    year: i32,
    month: u8,
    day: u8,
    sky: String,
    high: f32,
    low: f32,
}

impl SavedReport {
    fn from_report(r: &Report) -> SavedReport {
        SavedReport {
            place: r.place.clone(),
            country: r.country.clone(),
            now: r.now,
            feels: r.feels,
            sky: sky_name(r.sky).into(),
            words: r.words.into(),
            is_day: r.is_day,
            days: r
                .days
                .iter()
                .map(|d| SavedDay {
                    year: d.day.year,
                    month: d.day.month,
                    day: d.day.day,
                    sky: sky_name(d.sky).into(),
                    high: d.high,
                    low: d.low,
                })
                .collect(),
        }
    }

    fn into_report(self) -> Report {
        Report {
            place: self.place,
            country: self.country,
            now: self.now,
            feels: self.feels,
            sky: sky_from_name(&self.sky),
            words: words_static(&self.words),
            is_day: self.is_day,
            days: self
                .days
                .into_iter()
                .map(|d| DayAhead {
                    day: Day { year: d.year, month: d.month, day: d.day },
                    sky: sky_from_name(&d.sky),
                    high: d.high,
                    low: d.low,
                })
                .collect(),
            hourly: Vec::new(),
        }
    }
}

fn file() -> PathBuf {
    crate::config::data_dir().join("weather-cache.json")
}

fn read() -> Saved {
    let Ok(bytes) = std::fs::read(file()) else { return Saved::default() };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write(saved: &Saved) {
    let path = file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(saved) {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        if std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The cached answer for `key` and when it was saved (tick ms).
pub fn load(key: &str) -> Option<(u64, Report)> {
    let saved = read();
    let entry = saved.entries.get(key)?;
    Some((entry.at, entry.report.clone().into_report()))
}

pub fn save(key: &str, report: &Report, at: u64) {
    let mut saved = read();
    saved.entries.insert(key.to_string(), SavedEntry { at, report: SavedReport::from_report(report) });
    while saved.entries.len() > MOST {
        let Some(oldest) = saved.entries.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone()) else { break };
        saved.entries.remove(&oldest);
    }
    write(&saved);
}

#[derive(Serialize, Deserialize, Default)]
struct SavedPlace {
    at: u64,
    city: String,
}

fn locate_file() -> PathBuf {
    crate::config::data_dir().join("weather-locate.json")
}

/// The town the network says this PC is in, from ipwho.is with
/// free.freeipapi.com as a fallback; kept for three hours.
pub fn locate() -> Result<String, Trouble> {
    let now = now_ms();
    let kept: SavedPlace = std::fs::read(locate_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if !kept.city.is_empty() && now.saturating_sub(kept.at) < LOCATE_TTL_MS {
        return Ok(kept.city);
    }
    let net = Net::new().map_err(|_| Trouble::Offline)?;
    let city = net
        .json("https://ipwho.is/")
        .ok()
        .flatten()
        .and_then(|v| parse_ipwho(&v))
        .or_else(|| net.json("https://free.freeipapi.com/api/json").ok().flatten().and_then(|v| parse_freeip(&v)));
    match city {
        Some(city) => {
            let path = locate_file();
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(bytes) = serde_json::to_vec(&SavedPlace { at: now, city: city.clone() }) {
                let _ = std::fs::write(path, bytes);
            }
            Ok(city)
        }
        None if !kept.city.is_empty() => Ok(kept.city),
        None => Err(Trouble::Offline),
    }
}

fn parse_ipwho(v: &Value) -> Option<String> {
    if v.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    v.get("city").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn parse_freeip(v: &Value) -> Option<String> {
    let city = v.get("cityName").or_else(|| v.get("city")).and_then(Value::as_str)?.trim();
    (!city.is_empty()).then(|| city.to_string())
}

/// For tests: a report built from the cache round trip.
#[allow(dead_code)]
fn sample_day() -> Option<Day> {
    parse_day("2026-12-18")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::sky::Sky;

    #[test]
    fn ip_answers_give_a_town() {
        assert_eq!(parse_ipwho(&serde_json::json!({"success": true, "city": "Changsha"})), Some("Changsha".into()));
        assert_eq!(parse_ipwho(&serde_json::json!({"success": false, "city": "X"})), None);
        assert_eq!(parse_freeip(&serde_json::json!({"cityName": "Lisbon"})), Some("Lisbon".into()));
        assert_eq!(parse_freeip(&serde_json::json!({"cityName": "  "})), None);
    }

    #[test]
    fn a_report_survives_the_saved_form() {
        let r = Report {
            place: "长沙市".into(),
            country: "CN".into(),
            now: 2.6,
            feels: -1.7,
            sky: Sky::Rain,
            words: "Rain",
            is_day: true,
            days: vec![DayAhead { day: Day { year: 2026, month: 12, day: 18 }, sky: Sky::Snow, high: 4.0, low: 0.0 }],
            hourly: Vec::new(),
        };
        let back = SavedReport::from_report(&r).into_report();
        assert_eq!(back, r);
    }
}
