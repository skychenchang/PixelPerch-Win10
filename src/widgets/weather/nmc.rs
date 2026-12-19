//! Weather from China's National Meteorological Center (nmc.cn). Asked only
//! once the user has typed a place; the place's name is all that is sent.

use serde_json::Value;

use super::{DAYS, DayAhead, Report, Trouble, describe, number, parse_day, text};
use crate::net::{Net, url_encode};

#[derive(Clone, Debug, PartialEq)]
struct Place {
    code: String,
    city: String,
}

/// A search answer: `"code|city|province|/url|lon|lat"` rows.
fn parse_search(v: &Value) -> Vec<Place> {
    let Some(rows) = v.get("data").and_then(Value::as_array) else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            let mut parts = row.as_str()?.split('|');
            let code = parts.next()?.trim();
            let city = parts.next()?.trim();
            (!code.is_empty() && !city.is_empty()).then(|| Place { code: code.to_string(), city: city.to_string() })
        })
        .collect()
}

/// The city station: prefer the city proper ("长沙市" for "长沙").
fn choose_place(asked: &str, places: &[Place]) -> Option<Place> {
    let q = asked.trim();
    if q.is_empty() {
        return None;
    }
    let city_proper = format!("{q}市");
    places
        .iter()
        .find(|p| p.city == city_proper)
        .or_else(|| places.iter().find(|p| p.city == q))
        .or_else(|| places.iter().find(|p| p.city.ends_with('市')))
        .or_else(|| places.first())
        .cloned()
}

fn part(d: &Value, name: &str) -> Option<(super::super::sky::Sky, f32)> {
    let weather = d.get(name)?.get("weather")?;
    let temp = number(weather.get("temperature"))?;
    Some((describe(text(weather, "info")).0, temp))
}

fn parse_day_ahead(d: &Value) -> Option<DayAhead> {
    let day = parse_day(text(d, "date"))?;
    let day_part = part(d, "day");
    let night_part = part(d, "night");
    let sky = day_part.or(night_part)?.0;
    let high = day_part.map(|p| p.1).or(night_part.map(|p| p.1))?;
    let low = night_part.map(|p| p.1).unwrap_or(high);
    let (high, low) = if low > high { (low, high) } else { (high, low) };
    Some(DayAhead { day, sky, high, low })
}

/// "2026-12-18 07:14" → minutes after midnight.
fn clock_minutes(s: &str) -> Option<u32> {
    let mut it = s.split_whitespace().last()?.split(':');
    let h: u32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn is_daytime(real: &Value) -> bool {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let now = t.wHour as u32 * 60 + t.wMinute as u32;
    let sun = real.get("sunriseSunset");
    let at = |key: &str| sun.and_then(|s| s.get(key)).and_then(Value::as_str).and_then(clock_minutes);
    match (at("sunrise"), at("sunset")) {
        (Some(rise), Some(set)) if rise < set => (rise..set).contains(&now),
        _ => (6 * 60..18 * 60).contains(&now),
    }
}

fn parse_report(place: Place, v: &Value) -> Option<Report> {
    let data = v.get("data")?;
    let real = data.get("real")?;
    let station = real.get("station");
    let city = station.and_then(|s| s.get("city")).and_then(Value::as_str).unwrap_or(&place.city).to_string();
    let weather = real.get("weather")?;
    let now = number(weather.get("temperature"))?;
    let feels = number(weather.get("feelst")).unwrap_or(now);
    let predict = data.get("predict")?;
    let detail = predict.get("detail")?.as_array()?;
    let days: Vec<DayAhead> = detail.iter().filter_map(parse_day_ahead).take(DAYS + 1).collect();
    let is_day = is_daytime(real);
    // The current condition is often missing; today's day or night words stand in.
    let info = weather
        .get("info")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "-" && *s != "9999")
        .map(str::to_string)
        .or_else(|| {
            let today = detail.first()?;
            let first = if is_day { "day" } else { "night" };
            let second = if is_day { "night" } else { "day" };
            let words = |part: &str| {
                today
                    .get(part)?
                    .get("weather")?
                    .get("info")?
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "-" && *s != "9999")
                    .map(str::to_string)
            };
            words(first).or_else(|| words(second))
        })
        .unwrap_or_default();
    let (sky, words) = describe(&info);
    Some(Report { place: city, country: "CN".into(), now, feels, sky, words, is_day, days, hourly: Vec::new() })
}

/// Looks a town up with the national service.
pub fn look_up(net: &Net, asked: &str) -> Result<Report, Trouble> {
    let find = format!("https://www.nmc.cn/essearch/api/autocomplete?q={}", url_encode(asked.trim()));
    let Some(found) = net.json(&find).map_err(|_| Trouble::Offline)? else { return Err(Trouble::Offline) };
    let Some(place) = choose_place(asked, &parse_search(&found)) else { return Err(Trouble::NoSuchPlace) };
    let url = format!("https://www.nmc.cn/rest/weather?stationid={}", url_encode(&place.code));
    net.json(&url)
        .map_err(|_| Trouble::Offline)?
        .and_then(|v| parse_report(place, &v))
        .ok_or(Trouble::Offline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::sky::Sky;

    const ANSWER: &str = r#"{"msg":"success","code":0,"data":{
        "real":{"station":{"code":"zOenJ","province":"湖南省","city":"长沙市","url":"/publish/forecast/AHN/changshashi.html"},
            "weather":{"temperature":2.6,"feelst":-1.7,"info":"-","img":"9999"},
            "sunriseSunset":{"sunrise":"2026-12-18 07:14","sunset":"2026-12-18 17:35"}},
        "predict":{"detail":[
            {"date":"2026-12-18","day":{"weather":{"info":"小雨","temperature":"4"}},"night":{"weather":{"info":"雨夹雪","temperature":"0"}}},
            {"date":"2026-12-19","day":{"weather":{"info":"小雪","temperature":"1"}},"night":{"weather":{"info":"多云","temperature":"-3"}}}
        ]}}}"#;

    fn changsha() -> Place {
        Place { code: "zOenJ".into(), city: "长沙市".into() }
    }

    #[test]
    fn reads_the_services_answer() {
        let r = parse_report(changsha(), &serde_json::from_str(ANSWER).unwrap()).unwrap();
        assert_eq!((r.place.as_str(), r.country.as_str()), ("长沙市", "CN"));
        assert_eq!((r.now, r.feels), (2.6, -1.7));
        assert_eq!(r.days[1], DayAhead { day: crate::calendar::dates::Day { year: 2026, month: 12, day: 19 }, sky: Sky::Snow, high: 1.0, low: -3.0 });
    }

    #[test]
    fn search_prefers_the_city_station() {
        let found = serde_json::json!({ "code": 0, "data": [
            "sgkrL|长沙|湖南省|/AHN/changsha.html|113.19|28.21",
            "zOenJ|长沙市|湖南省|/AHN/changshashi.html|112.96|28.26",
            "Wqsps|北京|北京市|/ABJ/beijing.html|116.46|39.8"
        ] });
        let places = parse_search(&found);
        assert_eq!(choose_place("长沙", &places), Some(Place { code: "zOenJ".into(), city: "长沙市".into() }));
        assert_eq!(choose_place("changsha", &places), Some(Place { code: "zOenJ".into(), city: "长沙市".into() }));
        assert_eq!(choose_place("北京", &places), Some(Place { code: "Wqsps".into(), city: "北京".into() }));
        assert_eq!(choose_place("没有这个地方", &[]), None);
        assert_eq!(choose_place("", &places), None);
        assert!(parse_search(&serde_json::json!({ "data": null })).is_empty());
    }

    #[test]
    fn an_answer_without_a_place_or_weather_is_no_answer() {
        assert_eq!(parse_report(changsha(), &serde_json::json!({ "data": "" })), None);
        assert_eq!(parse_report(changsha(), &serde_json::json!({ "data": { "real": {} } })), None);
    }

    /// Network check, run by hand: `cargo test weather_for_a_big_city -- --ignored`.
    #[test]
    #[ignore]
    fn weather_for_a_big_city() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let net = Net::new().unwrap();
        let r = look_up(&net, "长沙").unwrap();
        assert_eq!((r.place.as_str(), r.country.as_str(), r.days.len()), ("长沙市", "CN", DAYS + 1));
        assert_eq!(look_up(&net, "Qqzzxxyyvv"), Err(Trouble::NoSuchPlace));
    }
}
