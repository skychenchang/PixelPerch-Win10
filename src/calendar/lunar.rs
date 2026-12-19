//! Chinese lunar dates and the 24 solar terms, offline: a small year table
//! (1900-2099) and the usual solar-term formula. Used by the calendar for
//! the small line under the day.

use chrono::{Duration, NaiveDate, NaiveDateTime};

/// A lunar date; `leap` is true for a leap month (闰月).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LunarDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub leap: bool,
}

const START: (i32, u32, u32) = (1900, 1, 31);

fn start() -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(START.0, START.1, START.2)
}

fn leap_month(info: u32) -> u8 {
    (info % 16) as u8
}

fn month_days(info: u32, month: u8, leap: bool) -> u32 {
    if leap { (info >> 16) % 2 + 29 } else { (info >> (16 - month)) % 2 + 29 }
}

fn year_days(info: u32) -> u32 {
    let mut days = 0;
    for m in 1..=12u8 {
        days += month_days(info, m, false);
        if leap_month(info) == m {
            days += month_days(info, m, true);
        }
    }
    days
}

/// The lunar date for a solar (Gregorian) day.
pub fn from_solar(year: i32, month: u8, day: u8) -> Option<LunarDate> {
    let date = NaiveDate::from_ymd_opt(year, month as u32, day as u32)?;
    let mut offset = date.signed_duration_since(start()?).num_days();
    if offset < 0 {
        return None;
    }
    for (idx, &info) in YEAR_INFOS.iter().enumerate() {
        let days = i64::from(year_days(info));
        if offset < days {
            let mut left = offset as u32;
            for m in 1..=12u8 {
                let d = month_days(info, m, false);
                if left < d {
                    return Some(LunarDate { year: 1900 + idx as i32, month: m, day: (left + 1) as u8, leap: false });
                }
                left -= d;
                if leap_month(info) == m {
                    let d = month_days(info, m, true);
                    if left < d {
                        return Some(LunarDate { year: 1900 + idx as i32, month: m, day: (left + 1) as u8, leap: true });
                    }
                    left -= d;
                }
            }
            return None;
        }
        offset -= days;
    }
    None
}

/// The leap month of a lunar year, when it has one.
pub fn leap_month_of(year: i32) -> Option<u8> {
    let idx = usize::try_from(year - 1900).ok()?;
    let info = *YEAR_INFOS.get(idx)?;
    match leap_month(info) {
        0 => None,
        m => Some(m),
    }
}

const MONTH_NAMES: [&str; 12] = ["正", "二", "三", "四", "五", "六", "七", "八", "九", "十", "冬", "腊"];
const DAY_NAMES: [&str; 30] = [
    "初一", "初二", "初三", "初四", "初五", "初六", "初七", "初八", "初九", "初十", "十一", "十二", "十三", "十四", "十五", "十六", "十七", "十八", "十九", "二十", "廿一", "廿二", "廿三",
    "廿四", "廿五", "廿六", "廿七", "廿八", "廿九", "三十",
];

/// "腊月初八", with 闰 before a leap month.
pub fn lunar_text(l: &LunarDate) -> String {
    let month = MONTH_NAMES.get(usize::from(l.month.saturating_sub(1))).copied().unwrap_or("");
    let day = DAY_NAMES.get(usize::from(l.day.saturating_sub(1))).copied().unwrap_or("");
    format!("{}{month}月{day}", if l.leap { "闰" } else { "" })
}

/// The 24 solar terms, in the order they fall from 小寒.
pub const TERMS: [&str; 24] = [
    "小寒", "大寒", "立春", "雨水", "惊蛰", "春分", "清明", "谷雨", "立夏", "小满", "芒种", "夏至", "小暑", "大暑", "立秋", "处暑", "白露", "秋分", "寒露", "霜降", "立冬", "小雪", "大雪",
    "冬至",
];

const TERM_MINUTES: [i64; 24] = [
    0, 21208, 42467, 63836, 85337, 107014, 128867, 150921, 173149, 195551, 218072, 240693, 263343, 285989, 308563, 331033, 353350, 375494, 397447, 419210, 440795, 462224, 483532,
    504758,
];
const TROPICAL_YEAR_MS: f64 = 31_556_925_974.7;

fn term_date(year: i32, n: usize) -> Option<NaiveDate> {
    let base = NaiveDateTime::new(NaiveDate::from_ymd_opt(1900, 1, 6)?, chrono::NaiveTime::from_hms_opt(2, 5, 0)?);
    let ms = TROPICAL_YEAR_MS * f64::from(year - 1900) + *TERM_MINUTES.get(n)? as f64 * 60_000.0;
    Some((base + Duration::milliseconds(ms.round() as i64)).date())
}

/// The solar term falling on this day, if any.
pub fn solar_term(year: i32, month: u8, day: u8) -> Option<&'static str> {
    let date = NaiveDate::from_ymd_opt(year, month as u32, day as u32)?;
    let first = (usize::from(month).checked_sub(1)?) * 2;
    (first..first + 2).find_map(|n| (term_date(year, n)? == date).then_some(TERMS[n]))
}

fn next_day(year: i32, month: u8, day: u8) -> Option<(i32, u8, u8)> {
    let d = NaiveDate::from_ymd_opt(year, month as u32, day as u32)? + Duration::days(1);
    use chrono::Datelike;
    Some((d.year(), d.month() as u8, d.day() as u8))
}

/// What the calendar's small line says: a solar term, a festival, or the
/// lunar date.
pub fn describe(year: i32, month: u8, day: u8) -> String {
    if let Some(term) = solar_term(year, month, day) {
        return term.to_string();
    }
    let Some(l) = from_solar(year, month, day) else { return String::new() };
    if !l.leap {
        let festival = match (l.month, l.day) {
            (1, 1) => Some("春节"),
            (1, 15) => Some("元宵"),
            (5, 5) => Some("端午"),
            (8, 15) => Some("中秋"),
            (9, 9) => Some("重阳"),
            (12, 8) => Some("腊八"),
            _ => None,
        };
        if let Some(name) = festival {
            return name.to_string();
        }
    }
    if !l.leap
        && let Some((y, m, d)) = next_day(year, month, day)
        && let Some(nl) = from_solar(y, m, d)
        && nl.month == 1
        && nl.day == 1
        && !nl.leap
    {
        return "除夕".to_string();
    }
    lunar_text(&l)
}

static YEAR_INFOS: [u32; 200] = [
    0x4bd8, 0x4ae0, 0xa570, 0x54d5, 0xd260, 0xd950,
    0x16554, 0x56a0, 0x9ad0, 0x55d2, 0x4ae0, 0xa5b6,
    0xa4d0, 0xd250, 0x1d255, 0xb540, 0xd6a0, 0xada2,
    0x95b0, 0x14977, 0x4970, 0xa4b0, 0xb4b5, 0x6a50,
    0x6d40, 0x1ab54, 0x2b60, 0x9570, 0x52f2, 0x4970,
    0x6566, 0xd4a0, 0xea50, 0x16a95, 0x5ad0, 0x2b60,
    0x186e3, 0x92e0, 0x1c8d7, 0xc950, 0xd4a0, 0x1d8a6,
    0xb550, 0x56a0, 0x1a5b4, 0x25d0, 0x92d0, 0xd2b2,
    0xa950, 0xb557, 0x6ca0, 0xb550, 0x15355, 0x4da0,
    0xa5b0, 0x14573, 0x52b0, 0xa9a8, 0xe950, 0x6aa0,
    0xaea6, 0xab50, 0x4b60, 0xaae4, 0xa570, 0x5260,
    0xf263, 0xd950, 0x5b57, 0x56a0, 0x96d0, 0x4dd5,
    0x4ad0, 0xa4d0, 0xd4d4, 0xd250, 0xd558, 0xb540,
    0xb6a0, 0x195a6, 0x95b0, 0x49b0, 0xa974, 0xa4b0,
    0xb27a, 0x6a50, 0x6d40, 0xaf46, 0xab60, 0x9570,
    0x4af5, 0x4970, 0x64b0, 0x74a3, 0xea50, 0x6b58,
    0x5ac0, 0xab60, 0x96d5, 0x92e0, 0xc960, 0xd954,
    0xd4a0, 0xda50, 0x7552, 0x56a0, 0xabb7, 0x25d0,
    0x92d0, 0xcab5, 0xa950, 0xb4a0, 0xbaa4, 0xad50,
    0x55d9, 0x4ba0, 0xa5b0, 0x15176, 0x52b0, 0xa930,
    0x7954, 0x6aa0, 0xad50, 0x5b52, 0x4b60, 0xa6e6,
    0xa4e0, 0xd260, 0xea65, 0xd530, 0x5aa0, 0x76a3,
    0x96d0, 0x4afb, 0x4ad0, 0xa4d0, 0x1d0b6, 0xd250,
    0xd520, 0xdd45, 0xb5a0, 0x56d0, 0x55b2, 0x49b0,
    0xa577, 0xa4b0, 0xaa50, 0x1b255, 0x6d20, 0xada0,
    0x14b63, 0x9370, 0x49f8, 0x4970, 0x64b0, 0x168a6,
    0xea50, 0x6aa0, 0x1a6c4, 0xaae0, 0x92e0, 0xd2e3,
    0xc960, 0xd557, 0xd4a0, 0xda50, 0x5d55, 0x56a0,
    0xa6d0, 0x55d4, 0x52d0, 0xa9b8, 0xa950, 0xb4a0,
    0xb6a6, 0xad50, 0x55a0, 0xaba4, 0xa5b0, 0x52b0,
    0xb273, 0x6930, 0x7337, 0x6aa0, 0xad50, 0x14b55,
    0x4b60, 0xa570, 0x54e4, 0xd160, 0xe968, 0xd520,
    0xdaa0, 0x16aa6, 0x56d0, 0x4ae0, 0xa9d4, 0xa2d0,
    0xd150, 0xf252,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_years_days_map_to_the_first_lunar_day() {
        for (y, m, d) in [(2024, 2, 10), (2025, 1, 29), (2026, 2, 17)] {
            assert_eq!(from_solar(y, m, d), Some(LunarDate { year: y, month: 1, day: 1, leap: false }), "{y}-{m}-{d}");
        }
        assert_eq!(from_solar(1900, 1, 31), Some(LunarDate { year: 1900, month: 1, day: 1, leap: false }));
        assert_eq!(from_solar(2023, 3, 22), Some(LunarDate { year: 2023, month: 2, day: 1, leap: true }));
        assert_eq!(leap_month_of(2023), Some(2));
        assert_eq!(leap_month_of(2022), None);
        assert_eq!(from_solar(1899, 12, 31), None);
    }

    #[test]
    fn lunar_text_uses_the_usual_names() {
        assert_eq!(lunar_text(&LunarDate { year: 2026, month: 12, day: 8, leap: false }), "腊月初八");
        assert_eq!(lunar_text(&LunarDate { year: 2023, month: 2, day: 1, leap: true }), "闰二月初一");
        assert_eq!(lunar_text(&LunarDate { year: 2026, month: 1, day: 20, leap: false }), "正月二十");
        assert_eq!(lunar_text(&LunarDate { year: 2026, month: 11, day: 30, leap: false }), "冬月三十");
    }

    #[test]
    fn solar_terms_fall_on_their_days() {
        assert_eq!(solar_term(2024, 2, 4), Some("立春"));
        assert_eq!(solar_term(2024, 12, 21), Some("冬至"));
        assert_eq!(solar_term(2026, 2, 4), Some("立春"));
        assert_eq!(solar_term(2026, 2, 5), None);
    }

    #[test]
    fn festivals_and_the_new_years_eve_are_named() {
        assert_eq!(describe(2024, 2, 10), "春节");
        assert_eq!(describe(2024, 2, 4), "立春");
        assert_eq!(describe(2026, 2, 16), "除夕");
        assert_eq!(describe(2026, 3, 3), "元宵");
        assert_eq!(describe(2026, 2, 18), "雨水", "a solar term wins over the lunar day");
        assert_eq!(describe(2026, 2, 19), "正月初三");
    }
}
