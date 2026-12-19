//! Local `.ics` files: read from disk, never uploaded. The same reader as
//! followed calendars handles all-day, multi-day and repeating events.

use std::path::Path;

use chrono::{DateTime, NaiveDateTime, Utc};

use super::ics::{self, Event};

/// A larger file is refused.
const MOST_BYTES: u64 = 10 * 1024 * 1024;

/// The calendar's own name, or the file's name without `.ics`.
pub fn name_of(path: &str) -> String {
    let p = Path::new(path);
    p.file_stem().and_then(|s| s.to_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Calendar").chars().take(40).collect()
}

/// Reads the events of a local calendar file that touch `from..to` (local
/// minutes). Errors are short reasons, never the file's contents.
pub fn read_file(path: &str, from: i64, to: i64, local: &dyn Fn(DateTime<Utc>) -> NaiveDateTime) -> Result<(String, Vec<Event>), &'static str> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err("not a file");
    }
    let meta = std::fs::metadata(p).map_err(|_| "can't read the file")?;
    if meta.len() > MOST_BYTES {
        return Err("too large");
    }
    let bytes = std::fs::read(p).map_err(|_| "can't read the file")?;
    let text = String::from_utf8_lossy(&bytes);
    let events = ics::read(&text, from, to, local).ok_or("not a calendar")?;
    let name = ics::name(&text).unwrap_or_else(|| name_of(path));
    Ok((name, events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::dates::Day;

    fn local(t: DateTime<Utc>) -> NaiveDateTime {
        t.with_timezone(&chrono::Local).naive_local()
    }

    #[test]
    fn a_local_file_is_read_with_its_name_and_multi_day_events() {
        let path = std::env::temp_dir().join(format!("pixelperch-import-{}.ics", std::process::id()));
        let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-WR-CALNAME:家庭\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART;VALUE=DATE:20261218\r\nDTEND;VALUE=DATE:20261220\r\nSUMMARY:Trip\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        std::fs::write(&path, text).unwrap();
        let day = Day { year: 2026, month: 12, day: 18 }.number() * 1440;
        let (name, events) = read_file(path.to_str().unwrap(), day, day + 1440 * 30, &local).unwrap();
        assert_eq!(name, "家庭");
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day && events[0].start == day && events[0].end == day + 2 * 1440);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_missing_or_non_calendar_file_is_refused_without_leaking_it() {
        assert_eq!(name_of("C:\\x\\My Plans.ics"), "My Plans");
        let path = std::env::temp_dir().join(format!("pixelperch-import-bad-{}.ics", std::process::id()));
        std::fs::write(&path, "hello").unwrap();
        assert_eq!(read_file(path.to_str().unwrap(), 0, 10, &local), Err("not a calendar"));
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_file("C:\\definitely\\missing\\x.ics", 0, 10, &local), Err("not a file"));
    }
}
