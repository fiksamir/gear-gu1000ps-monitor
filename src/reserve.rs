//! An estimate of the charge of the separate inverter's battery. Nothing
//! measures it here: it is counted from how long the power was off and on
//! and what the settings say about the battery, starting from the last
//! charge the user read off the battery's own app.

use crate::channel::{fill, Light};
use crate::config::Config;
use crate::supply::{Period, Source};

/// Below this the window warns.
pub const LOW_PCT: f32 = 25.0;
/// A nominal 12 V LiFePO4 battery.
const BATTERY_V: f32 = 12.8;
/// Counting starts at most this far back, from a full battery: older
/// readings no longer matter, as it has been charged since.
const HORIZON_SECS: u64 = 7 * 86_400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reserve {
    pub pct: f32,
    /// How long it lasts at the usual consumption.
    pub minutes: u32,
}

impl Reserve {
    pub fn low(self) -> bool {
        self.pct < LOW_PCT
    }
}

/// None when no inverter battery is set up.
pub fn estimate(cfg: &Config, periods: &[Period], lights: &[Light], now: u64) -> Option<Reserve> {
    let capacity_wh = cfg.inverter_battery_ah as f32 * BATTERY_V;
    if capacity_wh <= 0.0 {
        return None;
    }
    let load_w = cfg.inverter_load_w as f32;
    let full_secs = capacity_wh / load_w * 3_600.0;
    let recharge_secs = cfg.inverter_charge_hours as f32 * 3_600.0;

    let oldest = now.saturating_sub(HORIZON_SECS);
    let (from, pct) = if (oldest..=now).contains(&cfg.inverter_read_at) {
        (cfg.inverter_read_at, cfg.inverter_read_pct as f32)
    } else {
        (oldest, 100.0)
    };
    let seen = periods.iter().filter(|p| p.to > from).map(|p| Light {
        from: p.from.max(from),
        to: p.to.min(now),
        on: p.source == Source::Mains,
    });
    let mut power: Vec<Light> = seen.chain(fill(periods, lights, from, now)).collect();
    power.sort_by_key(|l| l.from);
    // Where nothing is known the charge stays as it was.
    let pct = power.iter().fold(pct, |pct, l| {
        let secs = l.to.saturating_sub(l.from) as f32;
        let change = if l.on {
            secs / recharge_secs
        } else {
            -secs / full_secs
        };
        (pct + change * 100.0).clamp(0.0, 100.0)
    });
    Some(Reserve {
        pct,
        minutes: (pct / 100.0 * full_secs / 60.0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 2_000_000_000;

    /// 100 Ah at 128 W: 10 hours from full; recharged in 5.
    fn cfg() -> Config {
        Config {
            inverter_battery_ah: 100,
            inverter_load_w: 128,
            inverter_charge_hours: 5,
            ..Config::default()
        }
    }

    fn hours(from: i64, to: i64) -> (u64, u64) {
        let t = |h: i64| (T as i64 + h * 3_600) as u64;
        (t(from), t(to))
    }

    fn period(from: i64, to: i64, source: Source) -> Period {
        let (from, to) = hours(from, to);
        Period { from, to, source }
    }

    #[test]
    fn counts_outages_and_recharging() {
        // Off for 4 hours, 1 hour of mains, off for 2 more.
        let periods = [
            period(-7, -3, Source::Inverter),
            period(-3, -2, Source::Mains),
            period(-2, 0, Source::Inverter),
        ];
        let r = estimate(&cfg(), &periods, &[], T).unwrap();
        assert!((r.pct - 60.0).abs() < 0.1);
        assert!((359..=360).contains(&r.minutes));
        assert!(!r.low());
    }

    #[test]
    fn fills_in_from_the_channel() {
        let (from, to) = hours(-9, -1);
        let off = [Light {
            from,
            to,
            on: false,
        }];
        let r = estimate(&cfg(), &[period(-1, 0, Source::Inverter)], &off, T).unwrap();
        assert!((r.pct - 10.0).abs() < 0.1 && r.low());
    }

    #[test]
    fn starts_from_the_last_reading() {
        let mut c = cfg();
        c.inverter_read_at = hours(-1, 0).0;
        c.inverter_read_pct = 50;
        let periods = [period(-5, 0, Source::Inverter)];
        let r = estimate(&c, &periods, &[], T).unwrap();
        assert!((r.pct - 40.0).abs() < 0.1);
    }

    #[test]
    fn nothing_without_a_battery() {
        assert_eq!(estimate(&Config::default(), &[], &[], T), None);
    }
}
