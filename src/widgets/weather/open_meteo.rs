//! Weather from Open-Meteo (worldwide, no key). Geocoding first, then one
//! forecast call with current conditions and daily values.

use serde_json::Value;

use super::super::sky::Sky;
use super::{DAYS, DayAhead, Report, Trouble, number, parse_day};
use crate::net::{Net, url_encode};

#[derive(Clone, Debug, PartialEq)]
struct Geo {
    name: String,
    country: String,
    lat: f64,
    lon: f64,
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

fn pick_place(v: &Value, asked: &str) -> Option<Geo> {
    let list = v.get("results")?.as_array()?;
    let q = asked.trim().to_lowercase();
    let mut best: Option<&Value> = None;
    for item in list {
        let Some(name) = item.get("name").and_then(Value::as_str) else { continue };
        if name.trim().to_lowercase() == q {
            best = Some(item);
            break;
        }
        if best.is_none() {
            best = Some(item);
        }
    }
    let item = best?;
    let name = item.get("name")?.as_str()?.trim().to_string();
    let country = item.get("country_code").and_then(Value::as_str).unwrap_or("").trim().to_uppercase();
    let lat = item.get("latitude")?.as_f64()?;
    let lon = item.get("longitude")?.as_f64()?;
    (!name.is_empty()).then_some(Geo { name, country, lat, lon })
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
    let find = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=5&language=en&format=json",
        url_encode(asked.trim())
    );
    let found = net.json(&find).map_err(|_| Trouble::Offline)?.ok_or(Trouble::Offline)?;
    let Some(geo) = pick_place(&found, asked) else { return Err(Trouble::NoSuchPlace) };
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

    #[test]
    fn geocoding_prefers_an_exact_name() {
        let v = serde_json::json!({ "results": [
            { "name": "Changsha County", "country_code": "CN", "latitude": 1.0, "longitude": 2.0 },
            { "name": "Changsha", "country_code": "CN", "latitude": 28.2, "longitude": 112.9 }
        ]});
        let geo = pick_place(&v, "changsha").unwrap();
        assert_eq!((geo.name.as_str(), geo.country.as_str()), ("Changsha", "CN"));
        assert_eq!(pick_place(&serde_json::json!({"results": []}), "x"), None);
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
