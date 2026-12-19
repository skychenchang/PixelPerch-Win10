//! The Todo tab: tasks to tick off, some with a day ("pay rent friday"),
//! kept in `data\todos.json`.

pub mod panel;

use serde::{Deserialize, Serialize};

use crate::calendar::dates::Day;
use crate::calendar::words::{self, DAY_MIN};

/// The most tasks there are; more are not taken.
pub const MOST: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    Daily,
    Weekly,
}

impl Repeat {
    pub fn period(self) -> i64 {
        match self {
            Repeat::Daily => DAY_MIN,
            Repeat::Weekly => 7 * DAY_MIN,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    pub text: String,
    /// Minutes of local time since 1970, as in the calendar's reminders.
    pub due: Option<i64>,
    pub done: bool,
    pub added_ms: u64,
    /// A task that comes back every day or week.
    #[serde(default)]
    pub repeat: Option<Repeat>,
}

/// "every day" / "daily" / "every week" / "weekly" anywhere in the words.
fn take_repeat(text: &str) -> (String, Option<Repeat>) {
    let lower = text.to_lowercase();
    for (phrase, repeat) in [("every day", Repeat::Daily), ("daily", Repeat::Daily), ("every week", Repeat::Weekly), ("weekly", Repeat::Weekly)] {
        if let Some(pos) = lower.find(phrase) {
            // Whole words only.
            let before_ok = pos == 0 || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
            let end = pos + phrase.len();
            let after_ok = end >= lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
            if before_ok && after_ok {
                let mut rest = String::new();
                rest.push_str(&text[..pos]);
                rest.push_str(&text[end..]);
                let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
                return (rest, Some(repeat));
            }
        }
    }
    (text.to_string(), None)
}

/// What to do, when, and whether it repeats; `None` when nothing is typed.
pub fn parse_full(text: &str, now: i64) -> Option<(String, Option<i64>, Option<Repeat>)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (rest, repeat) = take_repeat(text);
    if rest.trim().is_empty() {
        return None;
    }
    let today = Day::from_number(now.div_euclid(DAY_MIN));
    let (what, due) = match words::read(&rest, today, now) {
        Ok((what, at)) => (what, Some(at)),
        Err(_) => (rest, None),
    };
    let due = due.or_else(|| repeat.map(|_| now));
    Some((what, due, repeat))
}

/// What to do and when; `None` when nothing is typed. A time that can't be
/// read, or is over, leaves the words as they are, without a day.
pub fn parse(text: &str, now: i64) -> Option<(String, Option<i64>)> {
    parse_full(text, now).map(|(what, due, _)| (what, due))
}

/// Ticks a task: a repeating one comes back on its next day or week instead
/// of being done; any other is simply ticked or unticked.
pub fn complete(t: &mut Todo, now: i64) {
    if t.done {
        t.done = false;
        return;
    }
    match t.repeat {
        Some(r) => {
            let period = r.period();
            let mut next = t.due.unwrap_or(now) + period;
            while next <= now {
                next += period;
            }
            t.due = Some(next);
            t.done = false;
        }
        None => t.done = true,
    }
}

/// A repeating task whose day has passed moves to its next day or week.
pub fn rollover(t: &mut Todo, now: i64) -> bool {
    let Some(r) = t.repeat else { return false };
    if t.done {
        return false;
    }
    let Some(due) = t.due else {
        t.due = Some(now);
        return true;
    };
    if due >= now {
        return false;
    }
    let period = r.period();
    let mut next = due + period;
    while next <= now {
        next += period;
    }
    t.due = Some(next);
    true
}

/// Rolls every repeating task forward to its next turn.
pub fn rollover_all(list: &mut [Todo], now: i64) -> bool {
    let mut changed = false;
    for t in list {
        changed |= rollover(t, now);
    }
    changed
}

/// Open tasks first: those with a day by their time, then the newest. Done
/// ones after, the newest first.
pub fn ordered(list: &[Todo]) -> Vec<Todo> {
    let mut out = list.to_vec();
    // Open before done, dated before undated, then by time or newest.
    out.sort_by_key(|t| (t.done, t.done || t.due.is_none(), if t.done { 0 } else { t.due.unwrap_or(0) }, std::cmp::Reverse(t.added_ms)));
    out
}

/// Still open, and its time is over.
pub fn overdue(t: &Todo, now: i64) -> bool {
    !t.done && t.due.is_some_and(|d| d < now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::words::Why;

    /// A Monday, 14:05.
    const TODAY: Day = Day { year: 2026, month: 12, day: 7 };

    fn now() -> i64 {
        TODAY.number() * DAY_MIN + 14 * 60 + 5
    }

    fn task(text: &str, due: Option<i64>, done: bool, added_ms: u64) -> Todo {
        Todo { text: text.into(), due, done, added_ms, repeat: None }
    }

    #[test]
    fn daily_and_weekly_tasks_repeat_and_roll_forward() {
        let (what, due, repeat) = parse_full("pay rent every day", now()).unwrap();
        assert_eq!((what.as_str(), repeat), ("pay rent", Some(Repeat::Daily)));
        assert!(due.unwrap() >= now() && due.unwrap() - now() < DAY_MIN, "starts today");
        let (what, _, repeat) = parse_full("water plants weekly", now()).unwrap();
        assert_eq!((what.as_str(), repeat), ("water plants", Some(Repeat::Weekly)));
        let (what, _, repeat) = parse_full("standup every week", now()).unwrap();
        assert_eq!((what.as_str(), repeat), ("standup", Some(Repeat::Weekly)));
        assert_eq!(parse_full("   ", now()), None);
        assert_eq!(parse_full("daily", now()), None);
        // Completing a repeating task keeps it open on its next turn.
        let mut t = Todo { text: "Water".into(), due: Some(now()), done: false, added_ms: 0, repeat: Some(Repeat::Daily) };
        complete(&mut t, now());
        assert!(!t.done);
        assert_eq!(t.due, Some(now() + DAY_MIN));
        // A plain task ticks and unticks.
        let mut p = Todo { text: "Buy".into(), due: None, done: false, added_ms: 0, repeat: None };
        complete(&mut p, now());
        assert!(p.done);
        complete(&mut p, now());
        assert!(!p.done);
        // An overdue repeating task rolls to the next future turn.
        let mut old = Todo { text: "Daily".into(), due: Some(now() - 3 * DAY_MIN + 60), done: false, added_ms: 0, repeat: Some(Repeat::Daily) };
        assert!(rollover(&mut old, now()));
        assert!(old.due.unwrap() > now() && old.due.unwrap() <= now() + DAY_MIN);
        assert!(!rollover(&mut old, now()));
    }

    #[test]
    fn a_task_with_a_day_gets_that_day() {
        let (what, due) = parse("pay rent friday", now()).unwrap();
        assert_eq!(what, "Pay rent");
        assert_eq!(due.map(|d| d.div_euclid(DAY_MIN) - TODAY.number()), Some(4));
    }

    #[test]
    fn a_task_without_a_time_has_no_date() {
        assert_eq!(parse("  buy milk ", now()), Some(("buy milk".into(), None)));
        assert_eq!(parse("   ", now()), None);
    }

    #[test]
    fn a_time_that_is_over_keeps_the_words_without_a_date() {
        let text = "report today 9am";
        assert_eq!(words::read(text, TODAY, now()), Err(Why::Past));
        assert_eq!(parse(text, now()), Some((text.into(), None)));
    }

    #[test]
    fn open_tasks_come_first_dated_by_day_then_the_newest() {
        let list = [
            task("done old", None, true, 1),
            task("undated old", None, false, 2),
            task("friday", Some(now() + 4 * DAY_MIN), false, 3),
            task("done new", Some(now()), true, 4),
            task("undated new", None, false, 5),
            task("tomorrow", Some(now() + DAY_MIN), false, 6),
        ];
        let names: Vec<String> = ordered(&list).into_iter().map(|t| t.text).collect();
        assert_eq!(names, ["tomorrow", "friday", "undated new", "undated old", "done new", "done old"]);
    }

    #[test]
    fn only_open_tasks_past_their_time_are_overdue() {
        assert!(overdue(&task("late", Some(now() - 1), false, 0), now()));
        assert!(!overdue(&task("late but done", Some(now() - 1), true, 0), now()));
        assert!(!overdue(&task("later", Some(now() + 1), false, 0), now()));
        assert!(!overdue(&task("whenever", None, false, 0), now()));
    }
}
