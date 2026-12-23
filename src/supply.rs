//! What fed the input over time: mains, a separate battery inverter or
//! nothing (the UPS on its battery). The service appends every finished
//! period to `%ProgramData%\GearUps\supply.csv`, kept for good (a few dozen
//! bytes per period), as the detailed history lasts only a few weeks.
//!
//! Line format: `from_unix,to_unix,source`. Time without readings (PC or
//! service off) is in no period.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::history::{Sample, GAP_SECS};
use crate::inverter::{Detector, GRACE_SECS};
use crate::winutil::data_dir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Mains,
    Inverter,
    Battery,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Mains, Source::Inverter, Source::Battery];

    fn key(self) -> &'static str {
        match self {
            Source::Mains => "mains",
            Source::Inverter => "inverter",
            Source::Battery => "battery",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub from: u64,
    pub to: u64,
    pub source: Source,
}

impl Period {
    fn to_line(self) -> String {
        format!("{},{},{}\n", self.from, self.to, self.source.key())
    }

    fn parse(line: &str) -> Option<Period> {
        let mut f = line.trim().split(',');
        let (from, to) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
        let key = f.next()?;
        let source = Source::ALL.into_iter().find(|s| s.key() == key)?;
        (from <= to).then_some(Period { from, to, source })
    }
}

/// Splits a sample series into periods of one source each.
#[derive(Debug, Default, Clone)]
pub struct Tracker {
    pub detector: Detector,
    list: Vec<Period>,
    /// The last of `list` is still going on.
    open: bool,
}

impl Tracker {
    pub fn new(detector: Detector) -> Tracker {
        Tracker {
            detector,
            ..Tracker::default()
        }
    }

    pub fn push(&mut self, s: &Sample) {
        let since = self.detector.push(s.t, s.input_v, s.on_battery);
        let source = match since {
            _ if s.on_battery => Source::Battery,
            Some(_) => Source::Inverter,
            None => Source::Mains,
        };
        if let Some(last) = self.list.last_mut().filter(|_| self.open) {
            if s.t < last.to || s.t - last.to > GAP_SECS {
                self.open = false;
            } else if last.source == source {
                last.to = s.t;
                return;
            } else {
                // The inverter is recognised minutes after it took over.
                let at = match since {
                    Some(since) if last.source == Source::Mains => since,
                    _ => s.t,
                };
                if source == Source::Inverter && at <= last.from + GRACE_SECS {
                    last.source = source;
                    last.to = s.t;
                    return;
                }
                last.to = at.clamp(last.from, s.t);
                let from = last.to;
                self.list.push(Period {
                    from,
                    to: s.t,
                    source,
                });
                return;
            }
        }
        self.list.push(Period {
            from: s.t,
            to: s.t,
            source,
        });
        self.open = true;
    }

    /// All periods, the current one included.
    pub fn periods(&self) -> &[Period] {
        &self.list
    }

    /// Takes the finished periods out, leaving only the current one.
    pub fn take_finished(&mut self) -> Vec<Period> {
        let n = self.list.len() - usize::from(self.open);
        self.list.drain(..n).collect()
    }
}

/// The periods of `list` after `end`, cut there.
fn after(list: &[Period], end: u64) -> impl Iterator<Item = Period> + '_ {
    list.iter()
        .filter(move |p| p.to > end)
        .map(move |p| Period {
            from: p.from.max(end),
            ..*p
        })
}

/// The recorded periods followed by those only the detailed history shows.
pub fn merge(recorded: &[Period], detailed: &[Period]) -> Vec<Period> {
    let end = recorded.last().map_or(0, |p| p.to);
    recorded
        .iter()
        .copied()
        .chain(after(detailed, end))
        .collect()
}

/// Seconds per source (in the order of `Source::ALL`) between two moments.
pub fn totals(list: &[Period], from: u64, to: u64) -> [u64; 3] {
    Source::ALL.map(|source| {
        list.iter()
            .filter(|p| p.source == source)
            .map(|p| p.to.min(to).saturating_sub(p.from.max(from)))
            .sum()
    })
}

pub fn path() -> PathBuf {
    data_dir().join("supply.csv")
}

pub fn load() -> Vec<Period> {
    let text = fs::read_to_string(path()).unwrap_or_default();
    text.lines().filter_map(Period::parse).collect()
}

/// Appends finished periods to the file, skipping what it already has.
pub struct Journal {
    end: u64,
}

impl Journal {
    pub fn open() -> Journal {
        Journal {
            end: load().last().map_or(0, |p| p.to),
        }
    }

    pub fn append(&mut self, finished: &[Period]) -> std::io::Result<()> {
        let new: Vec<Period> = after(finished, self.end).collect();
        let Some(last) = new.last() else {
            return Ok(());
        };
        let text: String = new.iter().map(|p| p.to_line()).collect();
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path())?
            .write_all(text.as_bytes())?;
        self.end = last.to;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: u64, input_v: f32, on_battery: bool) -> Sample {
        Sample {
            t,
            input_v,
            output_v: 226.0,
            load_pct: 10.0,
            battery_v: 27.0,
            on_battery,
            temp_c: f32::NAN,
            charge_pct: f32::NAN,
            counted_pct: f32::NAN,
        }
    }

    fn p(from: u64, to: u64, source: Source) -> Period {
        Period { from, to, source }
    }

    #[test]
    fn an_outage_is_battery_then_inverter_from_its_start() {
        let mut tr = Tracker::new(Detector::knowing(Some(226)));
        let mains = (0..200u64).map(|i| sample(i * 5, 222.0 + (i % 9) as f32, false));
        let battery = (200..210).map(|i| sample(i * 5, 0.0, true));
        let inverter = (210..300).map(|i| sample(i * 5, 226.0, false));
        for s in mains.chain(battery).chain(inverter) {
            tr.push(&s);
        }
        let want = [
            p(0, 1000, Source::Mains),
            p(1000, 1050, Source::Battery),
            p(1050, 1495, Source::Inverter),
        ];
        assert_eq!(tr.periods(), want);
        assert_eq!(tr.take_finished(), want[..2]);
        assert_eq!(tr.periods(), &want[2..]);
    }

    #[test]
    fn time_without_readings_is_in_no_period() {
        let mut tr = Tracker::default();
        for t in [0, 5, 10, 5000, 5005] {
            tr.push(&sample(t, 230.0, false));
        }
        let want = [p(0, 10, Source::Mains), p(5000, 5005, Source::Mains)];
        assert_eq!(tr.periods(), want);
        assert_eq!(totals(&want, 5, 5003), [8, 0, 0]);
    }

    #[test]
    fn merging_does_not_repeat_the_recorded_part() {
        let recorded = [p(0, 100, Source::Mains)];
        let detailed = [
            p(50, 100, Source::Mains),
            p(90, 150, Source::Battery),
            p(150, 200, Source::Inverter),
        ];
        assert_eq!(
            merge(&recorded, &detailed),
            [
                p(0, 100, Source::Mains),
                p(100, 150, Source::Battery),
                p(150, 200, Source::Inverter)
            ]
        );
    }

    #[test]
    fn lines_round_trip() {
        for source in Source::ALL {
            let x = p(10, 20, source);
            assert_eq!(Period::parse(&x.to_line()), Some(x));
        }
        assert_eq!(Period::parse("10,20"), None);
        assert_eq!(Period::parse("20,10,mains"), None);
    }

    /// Prints the inverter periods of the real history on this PC:
    /// `cargo test replay -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn replay() {
        let mut r = crate::history::Reader::default();
        r.refresh();
        let list = r.tracker.periods();
        println!(
            "{} periods, usual {:?}",
            list.len(),
            r.tracker.detector.usual_v()
        );
        for p in list.iter().filter(|p| p.source == Source::Inverter) {
            println!("{} .. {}: {} min", p.from, p.to, (p.to - p.from) / 60);
        }
    }
}
