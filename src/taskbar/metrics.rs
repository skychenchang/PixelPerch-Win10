//! Small resident readings (CPU, memory, network) kept only while the Task
//! Manager tab is open or the user asked for a resident reading.

/// One reading. Percentages are 0..100; memory in bytes; network in bytes
/// per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub cpu: f32,
    pub ram_used: u64,
    pub ram_total: u64,
    pub net_down: u64,
    pub net_up: u64,
}

/// Whether readings should be taken now: only while the panel that shows
/// them is open, or when the resident reading is switched on.
pub fn should_sample(resident: bool, panel_open: bool) -> bool {
    resident || panel_open
}

/// Turns the system's ever-growing received/sent byte counters into rates.
#[derive(Default)]
pub struct NetMeter {
    last: Option<(u64, u64, u64)>,
}

impl NetMeter {
    /// `rx`/`tx` are total bytes since boot, `now_ms` a monotonic time.
    pub fn update(&mut self, rx: u64, tx: u64, now_ms: u64) -> (u64, u64) {
        let Some((prx, ptx, pat)) = self.last else {
            self.last = Some((rx, tx, now_ms));
            return (0, 0);
        };
        self.last = Some((rx, tx, now_ms));
        let dt = now_ms.saturating_sub(pat);
        if dt == 0 {
            return (0, 0);
        }
        let rate = |now: u64, before: u64| now.saturating_sub(before).saturating_mul(1000) / dt;
        (rate(rx, prx), rate(tx, ptx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_only_when_open_or_resident() {
        assert!(should_sample(false, true));
        assert!(should_sample(true, false));
        assert!(!should_sample(false, false));
    }

    #[test]
    fn network_rates_come_from_total_counters() {
        let mut m = NetMeter::default();
        assert_eq!(m.update(1000, 500, 1000), (0, 0), "the first reading has no rate");
        assert_eq!(m.update(3000, 1500, 2000), (2000, 1000));
        assert_eq!(m.update(3000, 1500, 2000), (0, 0), "no time passed");
        // A counter reset (adapter restarted) never underflows.
        assert_eq!(m.update(100, 50, 3000), (0, 0));
    }
}
