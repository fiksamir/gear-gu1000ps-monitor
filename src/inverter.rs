//! Spotting a separate battery inverter in front of the UPS. Mains voltage
//! wanders by several volts within minutes; an inverter holds its output
//! within a volt for hours. So when the input stays that flat for
//! `WINDOW_SECS`, the UPS is most likely fed by an inverter. Mains does now
//! and then hold steady too (seen for up to ~80 min at night), but switching
//! between mains and the inverter drops the input for a moment (the UPS goes
//! on battery), so only a flat stretch that starts right after a dropout or
//! a gap in the readings counts. Once long stretches have shown the inverter's
//! usual voltage, it is told apart sooner and more surely: it sits on that very
//! volt from the first minutes, while mains only wanders around it. Still a
//! likelihood, not a fact: under a heavy load, say, the inverter sags a volt.
//!
//! The BMS of the inverter's battery, if there is one, knows better: a battery
//! being discharged feeds the input, one at rest or charging does not. While
//! its readings are fresh they decide, and the voltage only fills in for them.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::bms::{FRESH_SECS, IDLE_A};
use crate::history::GAP_SECS;
use crate::winutil::data_dir;

/// How long the input has to stay flat before it counts as an inverter.
pub const WINDOW_SECS: u64 = 15 * 60;
/// Share of the window within two neighbouring volts that turns the
/// detection on...
const ENTER: f32 = 0.95;
/// ...and the share below which it turns off again.
const LEAVE: f32 = 0.8;
/// How soon after the input came back the flat stretch has to start.
pub const GRACE_SECS: u64 = 60;
/// With the usual voltage known, this long on that very volt is enough...
const QUICK_SECS: u64 = 5 * 60;
/// ...and over a full window at least this share has to be on it: quiet mains
/// next to it stays below 0.8, the inverter above 0.9.
const EXACT: f32 = 0.85;
/// The battery gives at least this much while it feeds the PC (seen: 8 A and
/// more). Less than that, but more than `IDLE_A`, tells nothing.
const DISCHARGE_A: f32 = 5.0;
/// The BMS's current lags behind a switch of the supply: a reading sooner
/// than this after the input came back is about the time before.
const SETTLE_SECS: u64 = 15;
/// Below this the input is a dropout, not a supply.
const MIN_INPUT_V: f32 = 100.0;

/// Follows the input voltage poll by poll.
#[derive(Debug, Default, Clone)]
pub struct Detector {
    /// Readings of the last `WINDOW_SECS`: time and whole volts.
    window: VecDeque<(u64, i32)>,
    counts: HashMap<i32, u32>,
    since: Option<u64>,
    /// First reading after the input dropped out (or after a gap in the
    /// readings): switching between mains and inverter happens only then.
    reset_at: Option<u64>,
    /// Readings per volt of the current stretch, and its last reading.
    stretch: HashMap<i32, u64>,
    last_t: u64,
    /// Readings per volt of all stretches of at least `LEARN_SECS`: the
    /// inverter's usual output is the most common of them.
    learned: HashMap<i32, u64>,
    /// The usual output saved earlier, until `learned` has its own.
    known: Option<i32>,
    /// Readings per volt since `reset_at`.
    run: HashMap<i32, u64>,
    /// The last BMS reading that told the source: when, and whether it is
    /// the inverter; and the last one that told mains.
    told: Option<(u64, bool)>,
    told_mains: Option<u64>,
}

/// Stretches at least this long teach the inverter's usual voltage.
const LEARN_SECS: u64 = 60 * 60;
/// This long almost only on one volt since the input came back is an inverter
/// whatever its usual voltage was: another one, or its settings changed.
const RELEARN_SECS: u64 = 2 * 60 * 60;
const RELEARN: f32 = 0.97;

impl Detector {
    /// A detector that starts out with a saved usual voltage.
    pub fn knowing(known: Option<i32>) -> Detector {
        Detector {
            known,
            ..Detector::default()
        }
    }

    /// Takes a reading of the inverter battery's BMS (positive amps while
    /// charging); it counts from the next `push` on.
    pub fn note_bms(&mut self, t: u64, amps: f32) {
        if amps <= -DISCHARGE_A {
            self.told = Some((t, true));
        } else if amps > -IDLE_A {
            self.told = Some((t, false));
            self.told_mains = Some(t);
        }
    }

    /// Whether the input is the inverter's according to the BMS; None
    /// without a fresh reading of the present supply.
    pub fn by_bms(&self) -> Option<bool> {
        let settled = self.reset_at? + SETTLE_SECS;
        self.told
            .filter(|&(at, _)| at >= settled && at + FRESH_SECS >= self.last_t)
            .map(|(_, inverter)| inverter)
    }

    /// The last reading was the first one after a dropout or a gap.
    pub fn just_reset(&self) -> bool {
        self.reset_at == Some(self.last_t)
    }

    /// Feeds one reading; returns since when (unix seconds) the input has
    /// looked like an inverter's, if it does.
    pub fn push(&mut self, t: u64, input_v: f32, on_battery: bool) -> Option<u64> {
        // NaN counts as a dropout too.
        if on_battery || input_v.is_nan() || input_v < MIN_INPUT_V {
            self.reset();
            return None;
        }
        if self
            .window
            .back()
            .is_some_and(|&(last, _)| t <= last || t - last > GAP_SECS)
        {
            self.reset();
        }
        let v = input_v.round() as i32;
        self.reset_at.get_or_insert(t);
        self.last_t = t;
        *self.run.entry(v).or_default() += 1;
        let by_bms = self.by_bms();
        // Since the input came back it was mains, and it has not switched.
        let mains_at = self
            .told_mains
            .filter(|&at| self.reset_at.is_some_and(|r| at >= r + SETTLE_SECS));
        if by_bms == Some(false) {
            self.end_stretch();
        }
        if self.since.is_some() || mains_at.is_none() {
            self.relearn();
        }
        if self.since.is_some() {
            *self.stretch.entry(v).or_default() += 1;
        }
        self.window.push_back((t, v));
        *self.counts.entry(v).or_default() += 1;
        while let Some(&(old, ov)) = self.window.front() {
            if old + WINDOW_SECS >= t {
                break;
            }
            self.window.pop_front();
            if let Some(c) = self.counts.get_mut(&ov) {
                *c -= 1;
                if *c == 0 {
                    self.counts.remove(&ov);
                }
            }
        }
        match by_bms {
            Some(true) => {
                if self.since.is_none() {
                    self.since = mains_at.or(self.reset_at);
                    self.stretch = self.run.clone();
                }
                return self.since;
            }
            Some(false) => return None,
            None if self.since.is_none() && mains_at.is_some() => return None,
            None => {}
        }
        let first = self.window.front().map_or(t, |&(first, _)| first);
        let span = t - first;
        let full = span * 5 >= WINDOW_SECS * 4;
        let usual = self.usual_v();
        if self.since.is_none() && !full && (usual.is_none() || span < QUICK_SECS) {
            // Not enough readings yet to judge.
            return None;
        }
        let count = |v: i32| self.counts.get(&v).copied().unwrap_or(0);
        let share = |n: u32| n as f32 / self.window.len() as f32;
        // An inverter's reading flips between two neighbouring volts; once its
        // usual voltage is known, that has to be one of them.
        let band = share(match usual {
            Some(u) => count(u) + count(u - 1).max(count(u + 1)),
            None => self
                .counts
                .iter()
                .map(|(&v, &c)| c + count(v + 1))
                .max()
                .unwrap_or(0),
        });
        if self.since.is_some() {
            if band < LEAVE {
                self.end_stretch();
            }
            return self.since;
        }
        let flat = match usual.map(|u| share(count(u))) {
            Some(exact) => exact >= ENTER || (full && band >= ENTER && exact >= EXACT),
            None => band >= ENTER,
        };
        // Mains turning flat on its own is not a switch to the inverter: the
        // flat stretch has to start soon after the input came back.
        let fresh = self.reset_at.is_some_and(|r| first <= r + GRACE_SECS);
        if flat && fresh {
            // The flat stretch began with the window, not when it was noticed.
            self.since = Some(first);
            self.stretch = self.counts.iter().map(|(&v, &c)| (v, c as u64)).collect();
        }
        self.since
    }

    pub fn since(&self) -> Option<u64> {
        self.since
    }

    /// The inverter's usual output, once a long stretch has shown it.
    pub fn usual_v(&self) -> Option<i32> {
        self.learned
            .iter()
            .max_by_key(|&(v, c)| (*c, -*v))
            .map(|(v, _)| *v)
            .or(self.known)
    }

    fn relearn(&mut self) {
        let Some(from) = self.reset_at.filter(|r| self.last_t - r >= RELEARN_SECS) else {
            return;
        };
        let Some((&v, &n)) = self.run.iter().max_by_key(|&(_, n)| *n) else {
            return;
        };
        let all: u64 = self.run.values().sum();
        if n as f32 / all as f32 >= RELEARN && self.usual_v() != Some(v) {
            self.learned = HashMap::from([(v, n)]);
            self.since.get_or_insert(from);
        }
    }

    /// Ends the current stretch; a long one teaches the usual voltage.
    fn end_stretch(&mut self) {
        if let Some(since) = self.since.take() {
            if self.last_t.saturating_sub(since) >= LEARN_SECS {
                for (v, c) in self.stretch.drain() {
                    *self.learned.entry(v).or_default() += c;
                }
            }
        }
        self.stretch.clear();
    }

    pub fn reset(&mut self) {
        self.end_stretch();
        self.window.clear();
        self.counts.clear();
        self.run.clear();
        self.reset_at = None;
    }
}

#[derive(Serialize, Deserialize)]
struct Known {
    usual_v: i32,
}

fn path() -> PathBuf {
    data_dir().join("inverter.json")
}

/// The usual voltage saved by the service, so it outlives the history.
pub fn load_usual() -> Option<i32> {
    let text = fs::read_to_string(path()).ok()?;
    serde_json::from_str::<Known>(&text).ok().map(|k| k.usual_v)
}

pub fn save_usual(usual_v: i32) {
    if let Ok(text) = serde_json::to_string_pretty(&Known { usual_v }) {
        let _ = fs::write(path(), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(d: &mut Detector, from: u64, volts: impl IntoIterator<Item = f32>) -> Option<u64> {
        let mut out = None;
        for (i, v) in volts.into_iter().enumerate() {
            out = d.push(from + i as u64 * 5, v, false);
        }
        out
    }

    #[test]
    fn flat_input_is_an_inverter_since_the_window_start() {
        let mut d = Detector::default();
        // Under 80 % of the window (12 min) is not enough yet.
        assert_eq!(feed(&mut d, 1000, (0..140).map(|_| 226.0)), None);
        // An odd 227 still counts, and the start is backdated.
        let since = feed(&mut d, 1000 + 140 * 5, (0..20).map(|i| if i == 7 { 227.0 } else { 226.0 }));
        assert_eq!(since, Some(1000));
    }

    #[test]
    fn wandering_mains_is_not() {
        let mut d = Detector::default();
        let mains = (0..400).map(|i| 224.0 + (i * 7 % 9) as f32);
        assert_eq!(feed(&mut d, 0, mains), None);
    }

    #[test]
    fn mains_turning_flat_without_a_dropout_is_not() {
        let mut d = Detector::default();
        let mains = (0..240).map(|i| 224.0 + (i * 7 % 9) as f32);
        assert_eq!(feed(&mut d, 0, mains), None);
        assert_eq!(feed(&mut d, 1200, (0..400).map(|_| 229.0)), None);
        // After a dropout the same flat input does count.
        assert_eq!(d.push(3200, 0.0, true), None);
        assert_eq!(feed(&mut d, 3205, (0..200).map(|_| 226.0)), Some(3205));
    }

    #[test]
    fn one_dip_keeps_it_but_mains_ends_it() {
        let mut d = Detector::default();
        assert!(feed(&mut d, 0, (0..200).map(|_| 226.0)).is_some());
        assert!(d.push(1000, 221.0, false).is_some());
        let mains = (0..60).map(|i| 228.0 + (i % 6) as f32);
        assert_eq!(feed(&mut d, 1005, mains), None);
    }

    #[test]
    fn learns_the_usual_voltage_and_skips_flat_mains_elsewhere() {
        let mut d = Detector::default();
        // A long stretch at 226 V, ended by a dropout.
        assert!(feed(&mut d, 0, (0..800).map(|_| 226.0)).is_some());
        assert_eq!(d.push(4005, 0.0, true), None);
        assert_eq!(d.usual_v(), Some(226));
        // Flat 229 V after a dropout is now quiet mains...
        assert_eq!(feed(&mut d, 4010, (0..300).map(|_| 229.0)), None);
        // ...and so is 227/228 V, though 227 is next to 226...
        assert_eq!(d.push(5510, 0.0, true), None);
        let quiet = (0..300).map(|i| if i % 2 == 0 { 227.0 } else { 228.0 });
        assert_eq!(feed(&mut d, 5515, quiet), None);
        // ...and flat 227 V: the inverter sits on its very volt.
        assert_eq!(d.push(7015, 0.0, true), None);
        assert_eq!(feed(&mut d, 7020, (0..300).map(|_| 227.0)), None);
    }

    /// A detector that knows the inverter's 226 V, just after a dropout at 4005.
    fn taught() -> Detector {
        let mut d = Detector::default();
        feed(&mut d, 0, (0..800).map(|_| 226.0));
        d.push(4005, 0.0, true);
        assert_eq!(d.usual_v(), Some(226));
        d
    }

    #[test]
    fn known_voltage_is_spotted_in_five_minutes() {
        let mut d = taught();
        assert_eq!(feed(&mut d, 4010, (0..60).map(|_| 226.0)), None);
        assert_eq!(d.push(4310, 226.0, false), Some(4010));
    }

    #[test]
    fn mains_settling_next_to_the_usual_voltage_is_not() {
        let mut d = taught();
        // 4 minutes at 229 V, then quiet mains at 226/227 V.
        let mains = (0..48).map(|_| 229.0);
        let mains = mains.chain((0..400).map(|i| if i % 3 == 0 { 226.0 } else { 227.0 }));
        for (i, v) in mains.enumerate() {
            assert_eq!(d.push(4010 + i as u64 * 5, v, false), None);
        }
    }

    #[test]
    fn a_replaced_inverter_is_learned_anew() {
        let mut d = Detector::knowing(Some(226));
        // Two hours at 230 V: too odd for mains.
        assert_eq!(feed(&mut d, 0, (0..1440).map(|_| 230.0)), None);
        assert_eq!(d.push(7200, 230.0, false), Some(0));
        assert_eq!(d.usual_v(), Some(230));
    }

    #[test]
    fn drifting_off_the_usual_voltage_ends_the_stretch() {
        let mut d = taught();
        assert!(feed(&mut d, 4010, (0..200).map(|_| 226.0)).is_some());
        // Still flat, but around another voltage.
        assert_eq!(feed(&mut d, 5010, (0..100).map(|_| 228.0)), None);
    }

    /// The inverter's 226 V sagging to 225 V every other reading.
    fn sagging(n: usize) -> impl Iterator<Item = f32> {
        (0..n).map(|i| if i % 2 == 0 { 226.0 } else { 225.0 })
    }

    #[test]
    fn a_discharging_battery_tells_the_inverter() {
        let mut d = taught();
        // By its voltage alone a loaded inverter goes unnoticed.
        assert_eq!(feed(&mut d.clone(), 4010, sagging(400)), None);
        assert_eq!(feed(&mut d, 4010, sagging(10)), None);
        d.note_bms(4055, -12.0);
        assert_eq!(d.push(4060, 225.0, false), Some(4010));
        // It stays so while the BMS says it, however the voltage goes...
        for i in 1..200 {
            let t = 4060 + i * 5;
            d.note_bms(t, -12.0);
            assert_eq!(d.push(t, 220.0 + (i % 9) as f32, false), Some(4010));
        }
        // ...and ends with it.
        d.note_bms(5060, 0.0);
        assert_eq!(d.push(5065, 226.0, false), None);
    }

    #[test]
    fn the_inverter_outlasts_a_silent_bms() {
        let mut d = taught();
        feed(&mut d, 4010, sagging(10));
        d.note_bms(4055, -12.0);
        assert_eq!(feed(&mut d, 4060, sagging(400)), Some(4010));
    }

    #[test]
    fn a_resting_or_charging_battery_tells_mains() {
        for amps in [0.0, 17.0] {
            let mut d = taught();
            feed(&mut d, 4010, (0..10).map(|_| 226.0));
            d.note_bms(4055, amps);
            // Flat for hours, and the BMS silent for most of them.
            assert_eq!(feed(&mut d, 4060, (0..2000).map(|_| 226.0)), None);
        }
    }

    #[test]
    fn a_bms_reading_that_tells_nothing_is_skipped() {
        let mut d = taught();
        // From before the switch, right after it, and too small a current.
        d.note_bms(4000, -12.0);
        assert_eq!(d.push(4010, 230.0, false), None);
        d.note_bms(4017, -12.0);
        assert_eq!(d.push(4020, 230.0, false), None);
        d.note_bms(4040, -2.2);
        assert_eq!(d.push(4045, 230.0, false), None);
        assert_eq!(d.by_bms(), None);
    }

    #[test]
    fn battery_and_gaps_reset() {
        let mut d = Detector::default();
        assert!(feed(&mut d, 0, (0..200).map(|_| 226.0)).is_some());
        assert_eq!(d.push(1000, 226.0, true), None);
        assert_eq!(feed(&mut d, 1005, (0..100).map(|_| 226.0)), None);
        assert_eq!(d.push(1005 + 100 * 5 + GAP_SECS + 1, 226.0, false), None);
    }
}
