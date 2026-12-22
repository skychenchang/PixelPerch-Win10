//! Weather from Open-Meteo (worldwide, no key). Geocoding first, then one
//! forecast call with current conditions and daily values.

use serde_json::Value;

use super::super::sky::Sky;
use super::{DAYS, DayAhead, Report, Trouble, number, parse_day};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{Net, url_encode};

#[derive(Clone, Debug, PartialEq)]
struct Geo {
    name: String,
    country: String,
    lat: f64,
    lon: f64,
}

/// How many places of one name are asked for.
const MOST_PLACES: usize = 20;

/// A place found, and where it is: its county, region and country, as far
/// as they are known.
#[derive(Clone, Debug, PartialEq)]
struct Hit {
    geo: Geo,
    county: String,
    region: String,
    country: String,
}

impl Hit {
    /// "Ontario, Canada", with the county too when `long`.
    fn whereabouts(&self, long: bool) -> String {
        let county = if long { self.county.as_str() } else { "" };
        [county, &self.region, &self.country].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
    }

    /// Whether `rest` ("Ontario, Canada", "texas", "US") says it is this one.
    fn is_in(&self, rest: &str) -> bool {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let names = [&self.county, &self.region, &self.country, &self.geo.country];
        same(rest, &self.whereabouts(false)) || same(rest, &self.whereabouts(true)) || rest.split(',').all(|part| names.iter().any(|n| same(part, n)))
    }
}

/// The places in the service's answer, best match first.
fn parse_hits(v: &Value) -> Vec<Hit> {
    let hits = v.get("results").and_then(Value::as_array).into_iter().flatten();
    hits.filter_map(|h| {
        let text = |key| h.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let name = h.get("name")?.as_str()?.trim().to_string();
        if name.is_empty() {
            return None;
        }
        let geo = Geo {
            name,
            country: h.get("country_code").and_then(Value::as_str).unwrap_or("").trim().to_uppercase(),
            lat: h.get("latitude")?.as_f64()?,
            lon: h.get("longitude")?.as_f64()?,
        };
        Some(Hit { geo, county: text("admin2"), region: text("admin1"), country: text("country") })
    })
    .collect()
}

/// What to call each of `hits` so that they can be told apart, starting with
/// `asked` as typed: it is looked up again by that name. One that can't be
/// told from another before it is left out.
fn labels(asked: &str, hits: &[Hit]) -> Vec<String> {
    let twice = |h: &Hit| hits.iter().filter(|o| o.whereabouts(false) == h.whereabouts(false)).count() > 1;
    let mut out: Vec<String> = Vec::new();
    for h in hits {
        let at = h.whereabouts(twice(h));
        let label = if at.is_empty() { asked.to_string() } else { format!("{asked}, {at}") };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

/// WMO weather codes, as Open-Meteo uses them.
pub fn wmo(code: u64) -> (Sky, &'static str) {
    match code {
        0 => (Sky::Clear, k!("Clear sky")),
        1 | 2 => (Sky::Partly, k!("Partly cloudy")),
        3 => (Sky::Cloudy, k!("Cloudy")),
        45 | 48 => (Sky::Fog, k!("Fog")),
        51 | 53 | 55 | 56 | 57 => (Sky::Rain, k!("Drizzle")),
        61 | 63 => (Sky::Rain, k!("Rain")),
        65 => (Sky::Rain, k!("Heavy rain")),
        66 | 67 => (Sky::Rain, k!("Rain")),
        71 | 73 | 75 | 77 => (Sky::Snow, k!("Snow")),
        80 | 81 => (Sky::Rain, k!("Showers")),
        82 => (Sky::Rain, k!("Heavy rain")),
        85 | 86 => (Sky::Snow, k!("Snow")),
        95 | 96 | 99 => (Sky::Storm, k!("Thunderstorm")),
        _ => (Sky::Cloudy, k!("Cloudy")),
    }
}

fn search(net: &Net, name: &str, most: usize) -> Option<Vec<Hit>> {
    let find = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count={most}&language=en&format=json", url_encode(name));
    net.json(&find).ok().flatten().map(|v| parse_hits(&v))
}

/// The one place `asked` means: "London", or "London, Ontario, Canada" as
/// chosen from `find`'s list.
fn locate(net: &Net, asked: &str) -> Result<Geo, Trouble> {
    let asked = asked.trim();
    if let Some((name, rest)) = asked.split_once(',').filter(|(n, r)| !n.trim().is_empty() && !r.trim().is_empty()) {
        if let Some(hits) = search(net, name.trim(), MOST_PLACES)
            && let Some(h) = hits.into_iter().find(|h| h.is_in(rest))
        {
            return Ok(h.geo);
        }
    }
    let Some(hits) = search(net, asked, 5) else { return Err(Trouble::Offline) };
    let q = asked.to_lowercase();
    let best = hits.iter().find(|h| h.geo.name.trim().to_lowercase() == q).or_else(|| hits.first());
    best.map(|h| h.geo.clone()).ok_or(Trouble::NoSuchPlace)
}

/// Looks for the places called `asked` in the background; `AppEvent::Places`
/// brings what to call each (none when it couldn't be asked).
pub fn find(asked: String, tx: EventSender) {
    crate::net::spawn("places", move || {
        let found = Net::new().ok().and_then(|net| search(&net, &asked, MOST_PLACES)).unwrap_or_else(|| {
            log::debug("looking for a place failed");
            Vec::new()
        });
        let names = labels(&asked, &found);
        tx.send(AppEvent::Places { asked, names });
    });
}

fn parse_report(geo: &Geo, v: &Value) -> Option<Report> {
    let current = v.get("current")?;
    let now = number(current.get("temperature_2m"))?;
    let feels = number(current.get("apparent_temperature")).unwrap_or(now);
    let is_day = current.get("is_day").and_then(Value::as_f64).map(|n| n != 0.0).unwrap_or(true);
    let code = current.get("weather_code").and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64;
    let (sky, words) = wmo(code);
    let daily = v.get("daily")?;
    let times = daily.get("time")?.as_array()?;
    let codes = daily.get("weather_code").and_then(Value::as_array);
    let maxes = daily.get("temperature_2m_max").and_then(Value::as_array);
    let mins = daily.get("temperature_2m_min").and_then(Value::as_array);
    let mut days = Vec::new();
    for (i, time) in times.iter().take(DAYS + 1).enumerate() {
        let Some(day) = time.as_str().and_then(parse_day) else { continue };
        let high = number(maxes.and_then(|a| a.get(i))).unwrap_or(now);
        let low = number(mins.and_then(|a| a.get(i))).unwrap_or(high);
        let (high, low) = if low > high { (low, high) } else { (high, low) };
        let code = codes.and_then(|a| a.get(i)).and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64;
        days.push(DayAhead { day, sky: wmo(code).0, high, low });
    }
    (!days.is_empty()).then(|| Report {
        place: geo.name.clone(),
        country: geo.country.clone(),
        now,
        feels,
        sky,
        words,
        is_day,
        days,
        hourly: Vec::new(),
    })
}

pub fn look_up(net: &Net, asked: &str) -> Result<Report, Trouble> {
    let geo = locate(net, asked)?;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
         &current=temperature_2m,relative_humidity_2m,apparent_temperature,is_day,weather_code,wind_speed_10m\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,sunrise,sunset\
         &hourly=temperature_2m,weather_code,precipitation_probability&timezone=auto&forecast_days=7",
        geo.lat, geo.lon
    );
    let v = net.json(&url).map_err(|_| Trouble::Offline)?.ok_or(Trouble::Offline)?;
    parse_report(&geo, &v).ok_or(Trouble::Offline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::dates::Day;

    fn hit(county: &str, region: &str, country: &str, code: &str) -> Hit {
        Hit { geo: Geo { name: "London".into(), country: code.into(), lat: 51.5, lon: -0.12 }, county: county.into(), region: region.into(), country: country.into() }
    }

    #[test]
    fn places_of_one_name_are_told_apart_and_found_again_by_what_they_were_called() {
        let hits = [
            hit("Greater London", "England", "United Kingdom", "GB"),
            hit("", "Ontario", "Canada", "CA"),
            hit("Laurel", "Kentucky", "United States", "US"),
            hit("Pope", "Kentucky", "United States", "US"),
            hit("Pope", "Kentucky", "United States", "US"),
        ];
        let names = labels("London", &hits);
        assert_eq!(
            names,
            ["London, England, United Kingdom", "London, Ontario, Canada", "London, Laurel, Kentucky, United States", "London, Pope, Kentucky, United States"]
        );
        for (i, name) in names.iter().enumerate() {
            let rest = name.split_once(',').unwrap().1;
            assert_eq!(hits.iter().position(|h| h.is_in(rest)), Some(i), "{name}");
        }
        assert!(hits[1].is_in("ontario") && hits[1].is_in(" CA") && !hits[0].is_in("Ontario"));
        assert_eq!(labels("Atlantis", &[hit("", "", "", "")]), ["Atlantis"]);
    }

    #[test]
    fn geocoding_answers_a_place_by_its_country_and_code() {
        let v = serde_json::json!({ "results": [
            { "name": "Changsha County", "country_code": "CN", "latitude": 1.0, "longitude": 2.0 },
            { "name": "Changsha", "country_code": "CN", "latitude": 28.2, "longitude": 112.9 }
        ]});
        let hits = parse_hits(&v);
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[1].geo.name.as_str(), hits[1].geo.country.as_str()), ("Changsha", "CN"));
        assert!(parse_hits(&serde_json::json!({"results": []})).is_empty());
    }

    #[test]
    fn reads_current_and_daily_values() {
        let geo = Geo { name: "Changsha".into(), country: "CN".into(), lat: 28.2, lon: 112.9 };
        let v = serde_json::json!({
            "current": { "temperature_2m": 2.6, "apparent_temperature": -1.7, "is_day": 0, "weather_code": 61 },
            "daily": {
                "time": ["2026-12-18", "2026-12-19"],
                "weather_code": [61, 71],
                "temperature_2m_max": [4.0, 1.0],
                "temperature_2m_min": [0.0, -3.0]
            }
        });
        let r = parse_report(&geo, &v).unwrap();
        assert_eq!((r.place.as_str(), r.country.as_str(), r.now, r.feels, r.is_day), ("Changsha", "CN", 2.6, -1.7, false));
        assert_eq!(r.sky, Sky::Rain);
        assert_eq!(r.days.len(), 2);
        assert_eq!(r.days[1], DayAhead { day: Day { year: 2026, month: 12, day: 19 }, sky: Sky::Snow, high: 1.0, low: -3.0 });
        assert_eq!(wmo(95).0, Sky::Storm);
        assert_eq!(wmo(45).0, Sky::Fog);
    }
}
