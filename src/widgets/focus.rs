//! A small focus timer and water log for the Widgets tab. Everything is
//! local and only moves when the widget is open.

/// A countdown that keeps its end time, so it stays right while hidden.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusTimer {
    pub total_ms: u64,
    /// When it ends (tick ms), while running.
    ends_at: Option<u64>,
    /// Time left while paused (ms).
    left_ms: u64,
}

impl FocusTimer {
    pub fn new(minutes: u32) -> FocusTimer {
        let total_ms = u64::from(minutes.clamp(1, 180)) * 60_000;
        FocusTimer { total_ms, ends_at: None, left_ms: total_ms }
    }

    pub fn running(&self) -> bool {
        self.ends_at.is_some()
    }

    pub fn start(&mut self, now: u64) {
        if self.ends_at.is_none() && self.left_ms > 0 {
            self.ends_at = Some(now + self.left_ms);
        }
    }

    pub fn pause(&mut self, now: u64) {
        if let Some(end) = self.ends_at.take() {
            self.left_ms = end.saturating_sub(now);
        }
    }

    pub fn reset(&mut self) {
        self.ends_at = None;
        self.left_ms = self.total_ms;
    }

    /// Time left now; zero means finished.
    pub fn remaining(&self, now: u64) -> u64 {
        match self.ends_at {
            Some(end) => end.saturating_sub(now),
            None => self.left_ms,
        }
    }

    /// Call while drawing: true the first moment it reaches zero.
    pub fn tick(&mut self, now: u64) -> bool {
        if self.ends_at.is_some_and(|end| now >= end) {
            self.ends_at = None;
            self.left_ms = 0;
            return true;
        }
        false
    }

    /// "24:59"
    pub fn label(&self, now: u64) -> String {
        let secs = self.remaining(now).div_ceil(1000);
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// Cups of water today; a new day starts at zero.
#[derive(Clone, Debug, PartialEq)]
pub struct WaterLog {
    pub goal: u8,
    pub cups: u8,
    day: i32,
}

impl WaterLog {
    pub fn new(goal: u8, today: i32) -> WaterLog {
        WaterLog { goal: goal.clamp(1, 20), cups: 0, day: today }
    }

    /// Moves to `today`; returns true when a new day cleared the count.
    pub fn roll_day(&mut self, today: i32) -> bool {
        if today != self.day {
            self.day = today;
            self.cups = 0;
            true
        } else {
            false
        }
    }

    pub fn drink(&mut self) {
        self.cups = self.cups.saturating_add(1).min(self.goal);
    }

    pub fn undo(&mut self) {
        self.cups = self.cups.saturating_sub(1);
    }

    pub fn done(&self) -> bool {
        self.cups >= self.goal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_focus_timer_counts_down_pauses_and_finishes_once() {
        let mut t = FocusTimer::new(25);
        assert_eq!(t.label(1000), "25:00");
        t.start(1000);
        assert!(t.running());
        assert_eq!(t.remaining(61_000), 24 * 60_000);
        assert_eq!(t.label(61_000), "24:00");
        t.pause(121_000);
        assert_eq!(t.remaining(500_000), 23 * 60_000, "paused time doesn't count");
        t.start(500_000);
        assert!(!t.tick(500_000 + 23 * 60_000 - 1));
        assert!(t.tick(500_000 + 23 * 60_000), "finishes once");
        assert!(!t.tick(500_000 + 23 * 60_000 + 1000));
        assert_eq!(t.label(0), "00:00");
        t.reset();
        assert_eq!(t.remaining(0), 25 * 60_000);
    }

    #[test]
    fn water_resets_on_a_new_day_and_stops_at_the_goal() {
        let mut w = WaterLog::new(3, 100);
        w.drink();
        w.drink();
        assert_eq!((w.cups, w.done()), (2, false));
        w.drink();
        w.drink();
        assert_eq!((w.cups, w.done()), (3, true), "no more than the goal");
        w.undo();
        assert_eq!(w.cups, 2);
        assert!(w.roll_day(101));
        assert_eq!((w.cups, w.done()), (0, false));
        assert!(!w.roll_day(101));
    }
}
