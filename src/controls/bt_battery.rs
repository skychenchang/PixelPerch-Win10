//! Bluetooth battery levels and a low-battery alert that fires once per
//! drop. A device that reports no level is only "connected", never low.

use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowBattery {
    pub address: String,
    pub percent: u8,
}

/// Reads Windows' device properties (`System.Devices.BatteryLife` in
/// percent, `System.Devices.BatteryPlusCharging` for charging).
pub fn parse_battery(props: &[(String, String)]) -> Option<Battery> {
    let get = |name: &str| props.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
    let raw = get("System.Devices.BatteryLife").or_else(|| get("System.Devices.BatteryLevel"))?;
    let n: i32 = raw.parse().ok()?;
    if !(0..=100).contains(&n) {
        return None;
    }
    let charging = get("System.Devices.BatteryPlusCharging").is_some_and(|v| v == "2" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("charging"));
    Some(Battery { percent: n as u8, charging })
}

/// Remembers which devices already had their low-battery alert.
#[derive(Default)]
pub struct LowWatch {
    alerted: HashSet<String>,
}

impl LowWatch {
    /// One device's latest reading: `Some` when the alert should be shown now.
    /// Below `threshold` alerts once; charging or back above `threshold + 5`
    /// arms it again.
    pub fn update(&mut self, address: &str, battery: Option<Battery>, threshold: u8) -> Option<LowBattery> {
        let Some(b) = battery else {
            // No battery reading: connected only, nothing to warn about.
            self.alerted.remove(address);
            return None;
        };
        if b.charging || b.percent > threshold.saturating_add(5) {
            self.alerted.remove(address);
            return None;
        }
        if b.percent <= threshold && self.alerted.insert(address.to_string()) {
            return Some(LowBattery { address: address.to_string(), percent: b.percent });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn reads_percent_and_charging_and_ignores_nonsense() {
        assert_eq!(parse_battery(&props(&[("System.Devices.BatteryLife", "35")])), Some(Battery { percent: 35, charging: false }));
        assert_eq!(
            parse_battery(&props(&[("System.Devices.BatteryLife", "80"), ("System.Devices.BatteryPlusCharging", "2")])),
            Some(Battery { percent: 80, charging: true })
        );
        assert_eq!(parse_battery(&props(&[("System.Devices.BatteryLife", "255")])), None);
        assert_eq!(parse_battery(&props(&[])), None, "no battery: connected only");
    }

    #[test]
    fn a_low_battery_alerts_once_and_rearms_after_charging() {
        let mut w = LowWatch::default();
        let low = Some(Battery { percent: 15, charging: false });
        assert_eq!(w.update("aa", low, 20), Some(LowBattery { address: "aa".into(), percent: 15 }));
        assert_eq!(w.update("aa", low, 20), None, "only once per drop");
        assert_eq!(w.update("aa", None, 20), None, "no battery is not low");
        // Charging, then dropping again alerts again.
        w.update("aa", Some(Battery { percent: 15, charging: true }), 20);
        assert_eq!(w.update("aa", low, 20), Some(LowBattery { address: "aa".into(), percent: 15 }));
        // A small change above the threshold arms it.
        w.update("bb", Some(Battery { percent: 18, charging: false }), 20);
        assert_eq!(w.update("bb", Some(Battery { percent: 30, charging: false }), 20), None);
        assert_eq!(w.update("bb", Some(Battery { percent: 20, charging: false }), 20).map(|a| a.percent), Some(20));
    }
}
