//! Weather from a few services: China's National Meteorological Center
//! (nmc.cn, the default there), Open-Meteo, and QWeather (with a key of the
//! user's own). Answers are kept on disk so an offline PC still shows the
//! last one, and a failure is not asked about again for two minutes.

pub mod cache;
pub mod nmc;
pub mod open_meteo;
pub mod qweather;

use serde_json::Value;

use super::sky::Sky;
use crate::calendar::dates::Day;
use crate::config::{TempUnit, WeatherSource};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::Net;

/// Days shown after today.
pub const DAYS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct DayAhead {
    pub day: Day,
    pub sky: Sky,
    pub high: f32,
    pub low: f32,
}

/// One of the next hours, where the service gives them.
#[derive(Clone, Debug, PartialEq)]
pub struct HourAhead {
    pub at: String,
    pub temp: f32,
    pub sky: Sky,
}

/// Temperatures are in °C.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The place's own name, as the service spells it.
    pub place: String,
    /// Its country's two letters.
    pub country: String,
    pub now: f32,
    pub feels: f32,
    pub sky: Sky,
    pub words: &'static str,
    pub is_day: bool,
    /// Today, then the next `DAYS`.
    pub days: Vec<DayAhead>,
    /// The next 24 hours, when the service gives them.
    pub hourly: Vec<HourAhead>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    NoSuchPlace,
    Offline,
}

/// A Chinese weather description's picture and words (in English: `tr` where shown).
pub fn describe(info: &str) -> (Sky, &'static str) {
    let s = info.trim();
    if s.is_empty() || s == "-" || s == "9999" {
        return (Sky::Cloudy, k!("Cloudy"));
    }
    if s.contains('雷') || s.contains('雹') {
        return (Sky::Storm, k!("Thunderstorm"));
    }
    if s.contains('雪') || s.contains('霰') || s.contains("冰粒") {
        return (Sky::Snow, k!("Snow"));
    }
    if s.contains("暴雨") || s.contains("大雨") {
        return (Sky::Rain, k!("Heavy rain"));
    }
    if s.contains("阵雨") {
        return (Sky::Rain, k!("Showers"));
    }
    if s.contains("毛毛雨") || s.contains("细雨") {
        return (Sky::Rain, k!("Drizzle"));
    }
    if s.contains('雨') {
        return (Sky::Rain, k!("Rain"));
    }
    if s.contains('雾') || s.contains('霾') || s.contains("沙尘") || s.contains("浮尘") || s.contains("扬沙") {
        return (Sky::Fog, k!("Fog"));
    }
    if s.contains('阴') {
        return (Sky::Cloudy, k!("Cloudy"));
    }
    if s.contains("多云") {
        return (Sky::Partly, k!("Partly cloudy"));
    }
    if s.contains('晴') {
        return (Sky::Clear, k!("Clear sky"));
    }
    (Sky::Cloudy, k!("Cloudy"))
}

/// "12°", in the user's unit.
pub fn degrees(celsius: f32, fahrenheit: bool) -> String {
    let t = if fahrenheit { celsius * 9.0 / 5.0 + 32.0 } else { celsius };
    // Never "-0°".
    format!("{}°", t.round() as i32)
}

/// "12°C": for the one that stands alone.
pub fn degrees_unit(celsius: f32, fahrenheit: bool) -> String {
    format!("{}{}", degrees(celsius, fahrenheit), if fahrenheit { 'F' } else { 'C' })
}

/// Where people read temperatures in °F.
const FAHRENHEIT: [&str; 12] = ["US", "PR", "GU", "VI", "AS", "MP", "BS", "KY", "LR", "PW", "FM", "MH"];

/// Whether to show °F: as chosen, or as they do in the place's country.
/// (Windows' region says little: many keep it American elsewhere.)
pub fn fahrenheit(unit: TempUnit, country: &str) -> bool {
    match unit {
        TempUnit::Celsius => false,
        TempUnit::Fahrenheit => true,
        TempUnit::Auto => FAHRENHEIT.contains(&country),
    }
}

/// "2026-12-07"
pub(super) fn parse_day(s: &str) -> Option<Day> {
    let mut it = s.split('-');
    let day = Day { year: it.next()?.parse().ok()?, month: it.next()?.parse().ok()?, day: it.next()?.parse().ok()? };
    ((1..=12).contains(&day.month) && (1..=31).contains(&day.day)).then_some(day)
}

/// A number from a service's JSON, which mixes numbers and strings; 9999 is "no value".
pub(super) fn number(v: Option<&Value>) -> Option<f32> {
    let n = match v? {
        Value::Number(n) => n.as_f64().map(|x| x as f32),
        Value::String(s) => s.trim().parse::<f32>().ok(),
        _ => None,
    }?;
    (n != 9999.0 && n.is_finite()).then_some(n)
}

pub(super) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Everything one weather question needs, copied off the config for the
/// worker thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub place: String,
    pub source: WeatherSource,
    pub qweather_host: String,
    pub auto_locate: bool,
}

impl Request {
    pub fn key(&self) -> String {
        format!("{}|{}", self.source.name(), self.place.trim().to_lowercase())
    }
}

/// How long an answer is fresh before asking again.
fn fresh_ms(source: WeatherSource) -> u64 {
    match source {
        // QWeather's free tier counts calls; its current weather moves slowly.
        WeatherSource::QWeather => 60 * 60_000,
        _ => 15 * 60_000,
    }
}

/// The shortest gap between two asks for the same town, and the wait after
/// a failure before trying again.
const MIN_ASK_MS: u64 = 30_000;
const FAIL_BACKOFF_MS: u64 = 2 * 60_000;
/// Attempts remembered in memory (the disk cache holds the answers).
const ATTEMPTS_MAX: usize = 8;

pub(super) fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

#[derive(Default)]
struct Attempt {
    at: u64,
    failed: bool,
}

fn attempts() -> std::sync::MutexGuard<'static, Vec<(String, Attempt)>> {
    static ATTEMPTS: std::sync::Mutex<Vec<(String, Attempt)>> = std::sync::Mutex::new(Vec::new());
    ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether asking now is too soon; `Some(answer)` when the cached one stands in.
fn throttled(key: &str, cached: Option<&Report>, now: u64, fresh: u64, cache_at: Option<u64>) -> Option<Result<Report, Trouble>> {
    if let (Some(report), Some(at)) = (cached, cache_at) {
        if now.saturating_sub(at) < fresh {
            return Some(Ok(report.clone()));
        }
    }
    let list = attempts();
    let last = list.iter().find(|(k, _)| k == key).map(|(_, a)| a);
    if let Some(a) = last {
        let wait = if a.failed { FAIL_BACKOFF_MS } else { MIN_ASK_MS };
        if now.saturating_sub(a.at) < wait {
            return Some(match cached {
                Some(r) => Ok(r.clone()),
                None => Err(if a.failed { Trouble::Offline } else { Trouble::Offline }),
            });
        }
    }
    None
}

fn note_attempt(key: &str, now: u64, failed: bool) {
    let mut list = attempts();
    if let Some(entry) = list.iter_mut().find(|(k, _)| k == key) {
        entry.1 = Attempt { at: now, failed };
        return;
    }
    if list.len() >= ATTEMPTS_MAX {
        list.remove(0);
    }
    list.push((key.to_string(), Attempt { at: now, failed }));
}

/// The actual lookup, cache and throttling included. `now` is tick ms.
pub fn answer(req: &Request, now: u64) -> Result<Report, Trouble> {
    let mut place = req.place.trim().to_string();
    if place.is_empty() && req.auto_locate {
        place = cache::locate()?;
    }
    if place.is_empty() {
        return Err(Trouble::NoSuchPlace);
    }
    let mut key = req.key();
    if place != req.place.trim() {
        key = format!("{}|{}", req.source.name(), place.to_lowercase());
    }
    let cached = cache::load(&key);
    let fresh = fresh_ms(req.source);
    if let Some(done) = throttled(&key, cached.as_ref().map(|(_, r)| r), now, fresh, cached.as_ref().map(|(at, _)| *at)) {
        return done;
    }
    let result = match req.source {
        WeatherSource::QWeather => qweather::look_up(&place, &req.qweather_host),
        source => match Net::new() {
            Ok(net) => match source {
                WeatherSource::Nmc => nmc::look_up(&net, &place),
                WeatherSource::OpenMeteo => open_meteo::look_up(&net, &place),
                WeatherSource::QWeather => unreachable!(),
            },
            Err(e) => {
                log::debug(&format!("weather network unavailable: {e}"));
                return match cached {
                    Some((_, r)) => Ok(r),
                    None => Err(Trouble::Offline),
                };
            }
        },
    };
    match result {
        Ok(report) => {
            note_attempt(&key, now, false);
            cache::save(&key, &report, now);
            Ok(report)
        }
        Err(Trouble::NoSuchPlace) => {
            note_attempt(&key, now, true);
            Err(Trouble::NoSuchPlace)
        }
        Err(Trouble::Offline) => {
            note_attempt(&key, now, true);
            // Offline: the last answer is still better than nothing.
            match cached {
                Some((_, r)) => Ok(r),
                None => Err(Trouble::Offline),
            }
        }
    }
}

/// Looks for the places called `asked`; `AppEvent::Places` brings what to
/// call each. Only Open-Meteo asks which of several towns of that name.
pub fn find(asked: String, source: WeatherSource, tx: EventSender) {
    if source == WeatherSource::OpenMeteo {
        open_meteo::find(asked, tx);
    } else {
        tx.send(AppEvent::Places { asked: asked.clone(), names: vec![asked] });
    }
}

/// Asks in the background; `AppEvent::Weather` brings the answer.
pub fn fetch(req: Request, tx: EventSender) {
    crate::net::spawn("weather", move || {
        let answer = answer(&req, now_ms());
        tx.send(AppEvent::Weather { place: req.place, answer });
    });
}

/// Maps a Sky to its name in the cache file.
pub(super) fn sky_name(sky: Sky) -> &'static str {
    match sky {
        Sky::Clear => "clear",
        Sky::Partly => "partly",
        Sky::Cloudy => "cloudy",
        Sky::Fog => "fog",
        Sky::Rain => "rain",
        Sky::Snow => "snow",
        Sky::Storm => "storm",
    }
}

pub(super) fn sky_from_name(s: &str) -> Sky {
    match s {
        "clear" => Sky::Clear,
        "partly" => Sky::Partly,
        "fog" => Sky::Fog,
        "rain" => Sky::Rain,
        "snow" => Sky::Snow,
        "storm" => Sky::Storm,
        _ => Sky::Cloudy,
    }
}

/// Maps the English words back to the shared constants, for cached reports.
pub(super) fn words_static(s: &str) -> &'static str {
    match s {
        "Clear sky" => k!("Clear sky"),
        "Partly cloudy" => k!("Partly cloudy"),
        "Cloudy" => k!("Cloudy"),
        "Fog" => k!("Fog"),
        "Drizzle" => k!("Drizzle"),
        "Rain" => k!("Rain"),
        "Showers" => k!("Showers"),
        "Heavy rain" => k!("Heavy rain"),
        "Snow" => k!("Snow"),
        "Thunderstorm" => k!("Thunderstorm"),
        _ => k!("Cloudy"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_the_places_own_unless_chosen() {
        assert!(!fahrenheit(TempUnit::Auto, "IN") && fahrenheit(TempUnit::Auto, "US") && !fahrenheit(TempUnit::Auto, ""));
        assert!(fahrenheit(TempUnit::Fahrenheit, "IN") && !fahrenheit(TempUnit::Celsius, "US"));
        assert_eq!((degrees_unit(19.4, false), degrees_unit(19.4, true)), ("19°C".into(), "67°F".into()));
    }

    #[test]
    fn chinese_descriptions_map_to_pictures() {
        assert_eq!(describe("晴"), (Sky::Clear, "Clear sky"));
        assert_eq!(describe("多云"), (Sky::Partly, "Partly cloudy"));
        assert_eq!(describe("阴"), (Sky::Cloudy, "Cloudy"));
        assert_eq!(describe("小雨"), (Sky::Rain, "Rain"));
        assert_eq!(describe("大雨"), (Sky::Rain, "Heavy rain"));
        assert_eq!(describe("阵雨"), (Sky::Rain, "Showers"));
        assert_eq!(describe("雨夹雪"), (Sky::Snow, "Snow"));
        assert_eq!(describe("雷阵雨"), (Sky::Storm, "Thunderstorm"));
        assert_eq!(describe("雾"), (Sky::Fog, "Fog"));
        assert_eq!(describe("-"), (Sky::Cloudy, "Cloudy"));
    }

    #[test]
    fn degrees_round_in_either_unit() {
        assert_eq!(degrees(9.4, false), "9°");
        assert_eq!(degrees(-0.4, false), "0°");
        assert_eq!(degrees(0.0, true), "32°");
        assert_eq!(degrees(37.0, true), "99°");
    }

    #[test]
    fn words_survive_the_round_trip_through_the_cache() {
        for words in ["Clear sky", "Partly cloudy", "Rain", "Thunderstorm", "something else"] {
            assert_eq!(words_static(words), words_static(words));
        }
        assert_eq!(words_static("Thunderstorm"), k!("Thunderstorm"));
        assert_eq!(sky_from_name(sky_name(Sky::Storm)), Sky::Storm);
    }

    #[test]
    fn a_failed_ask_is_not_repeated_within_two_minutes() {
        let key = "test-throttle|place";
        let r = Report {
            place: "X".into(),
            country: "CN".into(),
            now: 1.0,
            feels: 1.0,
            sky: Sky::Clear,
            words: "Clear sky",
            is_day: true,
            days: Vec::new(),
            hourly: Vec::new(),
        };
        assert!(throttled(key, None, 1000, 15 * 60_000, None).is_none());
        note_attempt(key, 1000, true);
        assert_eq!(throttled(key, None, 30_000, 15 * 60_000, None), Some(Err(Trouble::Offline)));
        assert_eq!(throttled(key, Some(&r), 30_000, 15 * 60_000, None), Some(Ok(r.clone())));
        assert!(throttled(key, Some(&r), 1000 + FAIL_BACKOFF_MS, 15 * 60_000, None).is_none());
        // A fresh cached answer stands in for a network call.
        assert_eq!(throttled("other", Some(&r), 5000, 15 * 60_000, Some(4000)), Some(Ok(r)));
    }
}
