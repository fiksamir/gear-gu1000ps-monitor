//! The charge of the separate inverter's battery and how long it lasts. The
//! charge comes from the battery's BMS if there is a board that reads it.
//! Otherwise, or when the board falls silent, it is counted from how long the
//! power was off and on, the load the UPS reported meanwhile and what the
//! settings say about the battery and the other consumers, starting from the
//! last charge known: from the BMS or read by the user off the battery's app.

use serde::{Deserialize, Serialize};

use crate::bms::{Bms, IDLE_A};
use crate::channel::{fill, Light};
use crate::config::Config;
use crate::history::{Sample, ARCHIVE_SECS};
use crate::supply::{Period, Source};

/// Below this the window warns.
pub const LOW_PCT: f32 = 25.0;
/// A nominal 12 V LiFePO4 battery.
const BATTERY_V: f32 = 12.8;
/// Counting starts at most this far back, from a full battery: older
/// readings no longer matter, as it has been charged since.
pub const HORIZON_SECS: u64 = 7 * 86_400;
/// The load jumps every second; what is left is told from its mean over this.
pub const RECENT_SECS: u64 = 300;
/// The supply is known now if it was seen this recently.
const FRESH_SECS: u64 = 120;
/// Without current from this charge on, the battery is full.
const FULL_PCT: f32 = 95.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reserve {
    pub pct: f32,
    /// How long it lasts at the present consumption.
    pub minutes: u32,
    /// What the UPS takes now.
    pub ups_w: u32,
    /// The same with the other consumers.
    pub total_w: u32,
    /// Minutes until full, while it charges: the UPS is on the mains, or the
    /// BMS sees the current. 0 = full.
    pub full_in: Option<u32>,
    /// The BMS told the charge just now; otherwise it is an estimate.
    pub measured: bool,
}

/// The load of the UPS, oldest first.
pub struct Loads<'a> {
    /// 5-minute means. None where the PC was off: the UPS then takes next to
    /// nothing.
    pub archive: &'a [Sample],
    /// Readings of the last minutes (older ones are ignored).
    pub recent: &'a [Sample],
}

impl Loads<'_> {
    /// Mean percentage of the last `RECENT_SECS`.
    fn now_pct(&self, now: u64) -> f32 {
        let from = now.saturating_sub(RECENT_SECS);
        let (sum, n) = self
            .recent
            .iter()
            .rev()
            .take_while(|s| s.t >= from)
            .fold((0.0, 0u32), |(sum, n), s| (sum + s.load_pct, n + 1));
        if n > 0 {
            sum / n as f32
        } else {
            self.archive.last().map_or(0.0, |s| s.load_pct)
        }
    }

    /// Percentage times seconds from `from` to `to`.
    fn pct_secs(&self, from: u64, to: u64) -> f32 {
        let half = ARCHIVE_SECS / 2;
        let first = self.archive.partition_point(|s| s.t + half <= from);
        self.archive[first..]
            .iter()
            .take_while(|s| s.t < to + half)
            .map(|s| {
                let secs = (s.t + half).min(to).saturating_sub((s.t - half).max(from));
                s.load_pct * secs as f32
            })
            .sum()
    }
}

impl Reserve {
    pub fn low(self) -> bool {
        self.pct < LOW_PCT
    }

    /// "99 %" from the BMS, "~99 %" for an estimate.
    pub fn pct_text(self) -> String {
        let about = if self.measured { "" } else { "~" };
        format!("{about}{:.0} %", self.pct)
    }
}

/// None when no inverter battery is set up.
pub fn estimate(
    cfg: &Config,
    periods: &[Period],
    lights: &[Light],
    loads: &Loads,
    bms: Option<&Bms>,
    now: u64,
) -> Option<Reserve> {
    let capacity_wh = cfg.inverter_battery_ah as f32 * BATTERY_V;
    if capacity_wh <= 0.0 {
        return None;
    }
    let capacity_ws = capacity_wh * 3_600.0;
    let other_w = cfg.inverter_other_w as f32;
    let w_per_pct = cfg.ups_power_w as f32 / 100.0;
    let recharge_secs = cfg.inverter_charge_hours as f32 * 3_600.0;

    let oldest = now.saturating_sub(HORIZON_SECS);
    let by_user = (cfg.inverter_read_at, cfg.inverter_read_pct as f32);
    let by_bms = bms.map(|b| (b.read_at, b.battery.pct as f32));
    let (from, pct) = [Some(by_user), by_bms]
        .into_iter()
        .flatten()
        .filter(|(t, _)| (oldest..=now).contains(t))
        .max_by_key(|&(t, _)| t)
        .unwrap_or((oldest, 100.0));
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
            let ups_ws = loads.pct_secs(l.from, l.to) * w_per_pct;
            -(secs * other_w + ups_ws) / capacity_ws
        };
        (pct + change * 100.0).clamp(0.0, 100.0)
    });
    let fresh = bms.filter(|b| b.is_fresh(now)).map(|b| &b.battery);
    let pct = fresh.map_or(pct, |b| b.pct as f32);
    let ups_w = loads.now_pct(now) * w_per_pct;
    let total_w = ups_w + other_w;
    let charging = periods
        .last()
        .is_some_and(|p| p.source == Source::Mains && p.to + FRESH_SECS >= now);
    let charge_mins = ((100.0 - pct) / 100.0 * recharge_secs / 60.0).round() as u32;
    let full_in = match fresh {
        Some(b) if b.amps >= IDLE_A => Some(charge_mins),
        Some(b) if b.amps > -IDLE_A && pct >= FULL_PCT => Some(0),
        Some(_) => None,
        None => charging.then_some(charge_mins),
    };
    Some(Reserve {
        pct,
        // At least something is always on; keeps the time finite.
        minutes: (pct / 100.0 * capacity_ws / total_w.max(10.0) / 60.0) as u32,
        ups_w: ups_w.round() as u32,
        total_w: total_w.round() as u32,
        full_in,
        measured: fresh.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bms::Battery;

    const T: u64 = 2_000_000_000;

    const IDLE: Loads = Loads {
        archive: &[],
        recent: &[],
    };

    /// 100 Ah at 128 W: 10 hours from full; recharged in 5.
    fn cfg() -> Config {
        Config {
            inverter_battery_ah: 100,
            inverter_other_w: 128,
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
        let r = estimate(&cfg(), &periods, &[], &IDLE, None, T).unwrap();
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
        let r = estimate(
            &cfg(),
            &[period(-1, 0, Source::Inverter)],
            &off,
            &IDLE,
            None,
            T,
        )
        .unwrap();
        assert!((r.pct - 10.0).abs() < 0.1 && r.low());
    }

    #[test]
    fn starts_from_the_last_reading() {
        let mut c = cfg();
        c.inverter_read_at = hours(-1, 0).0;
        c.inverter_read_pct = 50;
        let periods = [period(-5, 0, Source::Inverter)];
        let r = estimate(&c, &periods, &[], &IDLE, None, T).unwrap();
        assert!((r.pct - 40.0).abs() < 0.1);
    }

    #[test]
    fn counts_the_load_of_the_ups() {
        let sample = |t: u64, load_pct: f32| Sample {
            t,
            input_v: 226.0,
            output_v: 226.0,
            load_pct,
            battery_v: 26.6,
            on_battery: false,
            temp_c: 40.0,
            charge_pct: 100.0,
            counted_pct: 100.0,
        };
        let c = Config {
            ups_power_w: 1_280,
            ..cfg()
        };
        // The PC took 128 W for the last 2 of 4 hours, and 384 W just now.
        let start = hours(-2, 0).0;
        let slots = (0..24).map(|i| sample(start + i * ARCHIVE_SECS + ARCHIVE_SECS / 2, 10.0));
        let archive: Vec<Sample> = slots.collect();
        let recent = [
            sample(T - 3_600, 90.0),
            sample(T - 9, 20.0),
            sample(T, 40.0),
        ];
        let loads = Loads {
            archive: &archive,
            recent: &recent,
        };
        let periods = [period(-4, 0, Source::Inverter)];
        let r = estimate(&c, &periods, &[], &loads, None, T).unwrap();
        assert!((r.pct - 40.0).abs() < 0.1);
        assert_eq!((r.ups_w, r.total_w), (384, 512));
        assert!((59..=60).contains(&r.minutes));
    }

    #[test]
    fn charges_on_the_mains() {
        // Off for 4 hours, then 1 of the 5 hours that charging takes.
        let mut periods = vec![
            period(-5, -1, Source::Inverter),
            period(-1, 0, Source::Mains),
        ];
        let r = estimate(&cfg(), &periods, &[], &IDLE, None, T).unwrap();
        assert!((r.pct - 80.0).abs() < 0.1);
        assert_eq!(r.full_in, Some(60));
        // The PC was off since: unknown.
        let later = estimate(&cfg(), &periods, &[], &IDLE, None, T + 3_600).unwrap();
        assert_eq!(later.full_in, None);
        periods.push(period(0, 1, Source::Inverter));
        let off = estimate(&cfg(), &periods, &[], &IDLE, None, T + 3_600).unwrap();
        assert_eq!(off.full_in, None);
    }

    #[test]
    fn nothing_without_a_battery() {
        assert_eq!(estimate(&Config::default(), &[], &[], &IDLE, None, T), None);
    }

    fn bms(age: u64, pct: u8, amps: f32) -> Bms {
        Bms {
            read_at: T - age,
            battery: Battery {
                pct,
                amps,
                ..Battery::default()
            },
            ..Bms::default()
        }
    }

    #[test]
    fn takes_the_charge_from_the_bms() {
        let periods = [period(-5, 0, Source::Inverter)];
        let r = estimate(&cfg(), &periods, &[], &IDLE, Some(&bms(60, 70, -9.0)), T).unwrap();
        assert!(r.measured);
        assert_eq!((r.pct, r.minutes, r.full_in), (70.0, 420, None));
    }

    #[test]
    fn counts_on_when_the_board_is_silent() {
        let periods = [period(-5, 0, Source::Inverter)];
        let old = bms(2 * 3_600, 70, -9.0);
        let r = estimate(&cfg(), &periods, &[], &IDLE, Some(&old), T).unwrap();
        assert!(!r.measured && (r.pct - 50.0).abs() < 0.1);
        // The user has read the app since.
        let mut c = cfg();
        c.inverter_read_at = hours(-1, 0).0;
        c.inverter_read_pct = 90;
        let r = estimate(&c, &periods, &[], &IDLE, Some(&old), T).unwrap();
        assert!((r.pct - 80.0).abs() < 0.1);
    }

    #[test]
    fn tells_charging_by_the_current() {
        let mains = [period(-1, 0, Source::Mains)];
        let full_in = |b: Bms| {
            estimate(&cfg(), &mains, &[], &IDLE, Some(&b), T)
                .unwrap()
                .full_in
        };
        assert_eq!(full_in(bms(9, 80, 17.0)), Some(60));
        assert_eq!(full_in(bms(9, 99, 0.0)), Some(0));
        // On the mains, but the charger is not switched on.
        assert_eq!(full_in(bms(9, 40, 0.0)), None);
        assert_eq!(full_in(bms(9, 99, -5.0)), None);
    }
}
