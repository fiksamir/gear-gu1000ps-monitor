//! Planned power cuts of one outage group. The service fetches DTEK's
//! schedule from the open mirror github.com/Baskerville42/outage-data-ua and
//! keeps every day it has seen in `%ProgramData%\GearUps\schedule.json`, as
//! the source only has today and, from the evening on, tomorrow.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::winutil::{data_dir, log};

const REFRESH: Duration = Duration::from_secs(15 * 60);
/// After a failure (no network yet at start, router without power).
const RETRY: Duration = Duration::from_secs(2 * 60);
const DAY_MIN: u32 = 24 * 60;

/// Files of the source and what they cover.
pub const REGIONS: [(&str, &str); 21] = [
    ("kyiv-region", "Київська область"),
    ("kyiv", "Київ"),
    ("cherkasy", "Черкаська область"),
    ("chernihiv", "Чернігівська область"),
    ("chernivtsi", "Чернівецька область"),
    ("dnipro", "Дніпропетровська область"),
    ("ivano-frankivsk", "Івано-Франківська область"),
    ("kharkiv", "Харківська область"),
    ("khmelnytskyi", "Хмельницька область"),
    ("kirovohrad", "Кіровоградська область"),
    ("lviv", "Львівська область"),
    ("mykolaiv", "Миколаївська область"),
    ("odesa", "Одеська область"),
    ("poltava", "Полтавська область"),
    ("rivne", "Рівненська область"),
    ("sumy", "Сумська область"),
    ("ternopil", "Тернопільська область"),
    ("volyn", "Волинська область"),
    ("zakarpattia", "Закарпатська область"),
    ("zaporizhzhia", "Запорізька область"),
    ("zhytomyr", "Житомирська область"),
];

/// "3.2" and the like; anything else would never be found in the source.
pub fn valid_group(group: &str) -> bool {
    let num = |s: &str| (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    group.split_once('.').is_some_and(|(a, b)| num(a) && num(b))
}

/// Minutes of the local day, `from..to`.
pub type Range = (u32, u32);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Day {
    /// The group these hours were for: people get moved between groups.
    pub group: String,
    pub off: Vec<Range>,
    #[serde(default)]
    pub maybe: Vec<Range>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// When DTEK last changed the schedule, as it says itself.
    pub updated: String,
    /// By days since 1970-01-01, local.
    pub days: BTreeMap<i64, Day>,
}

pub fn path() -> PathBuf {
    data_dir().join("schedule.json")
}

impl Schedule {
    pub fn load() -> Option<Schedule> {
        serde_json::from_str(&fs::read_to_string(path()).ok()?).ok()
    }

    fn save(&self) -> std::io::Result<()> {
        // Through a second file: the window may be reading this one.
        let tmp = path().with_extension("tmp");
        fs::write(&tmp, serde_json::to_string(self)?)?;
        fs::rename(tmp, path())
    }

    /// Takes over the days the source has for `group`.
    fn update(&mut self, json: &Value, group: &str) -> Result<(), String> {
        let fact = &json["fact"];
        let data = fact["data"].as_object().ok_or("немає розділу fact.data")?;
        let mut found = false;
        for (ts, groups) in data {
            let (Ok(ts), Some(hours)) = (ts.parse::<i64>(), groups.get(format!("GPV{group}")))
            else {
                continue;
            };
            // Local midnight; noon UTC-wise falls on the right day all year.
            let day = (ts + 43_200).div_euclid(86_400);
            self.days.insert(
                day,
                Day {
                    group: group.into(),
                    off: ranges(hours, ["no", "first", "second"]),
                    maybe: ranges(hours, ["maybe", "mfirst", "msecond"]),
                },
            );
            found = true;
        }
        if !found && !data.is_empty() {
            return Err(format!("групи {group} немає"));
        }
        if let Some(u) = fact["update"].as_str() {
            self.updated = u.into();
        }
        Ok(())
    }

    /// Whether a cut is planned at `minute` of `day`, and when that changes,
    /// in minutes from the start of `day` (None: not within the known days).
    pub fn at(&self, day: i64, minute: u32) -> Option<(bool, Option<u32>)> {
        let today = self.days.get(&day)?;
        let mut off = today.off.clone();
        let mut end = DAY_MIN;
        if let Some(next) = self.days.get(&(day + 1)) {
            end += DAY_MIN;
            for &(a, b) in &next.off {
                let (a, b) = (a + DAY_MIN, b + DAY_MIN);
                match off.last_mut() {
                    Some(last) if last.1 == a => last.1 = b,
                    _ => off.push((a, b)),
                }
            }
        }
        Some(match off.iter().find(|r| r.1 > minute) {
            Some(&(a, b)) if a <= minute => (true, Some(b).filter(|&b| b < end)),
            next => (false, next.map(|r| r.0)),
        })
    }
}

/// Hours of the source ("1" is 00:00-01:00) with one of the given values:
/// the whole hour, its first half, its second half.
fn ranges(hours: &Value, [whole, first, second]: [&str; 3]) -> Vec<Range> {
    let mut out: Vec<Range> = Vec::new();
    for h in 0..24 {
        let (a, b) = match hours[(h + 1).to_string()].as_str() {
            Some(v) if v == whole => (0, 60),
            Some(v) if v == first => (0, 30),
            Some(v) if v == second => (30, 60),
            _ => continue,
        };
        let (a, b) = (h * 60 + a, h * 60 + b);
        match out.last_mut() {
            Some(last) if last.1 == a => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

/// "06:00", also for minutes past the first day.
pub fn hm(minute: u32) -> String {
    match minute {
        DAY_MIN => "24:00".into(),
        m => format!("{:02}:{:02}", m / 60 % 24, m % 60),
    }
}

fn fetch(region: &str) -> Result<Value, String> {
    let url = format!(
        "https://raw.githubusercontent.com/Baskerville42/outage-data-ua/main/data/{region}.json"
    );
    let mut reply = crate::telegram::agent(Duration::from_secs(20))
        .get(&url)
        .call()
        .map_err(|e| e.to_string())?;
    if reply.status() != 200 {
        return Err(format!("відповідь {}", reply.status()));
    }
    reply.body_mut().read_json().map_err(|e| e.to_string())
}

fn refresh(region: &str, group: &str) -> Result<(), String> {
    let json = fetch(region)?;
    let old = Schedule::load();
    let mut new = old.clone().unwrap_or_default();
    new.update(&json, group)?;
    if old.as_ref() != Some(&new) {
        new.save().map_err(|e| e.to_string())?;
        log(&format!("графік відключень групи {group} оновлено"));
    }
    Ok(())
}

/// Keeps `schedule.json` fresh while a group is set. On its own thread, so
/// a slow network never holds up watching the UPS.
pub fn spawn() {
    thread::spawn(|| {
        let mut current = (String::new(), String::new());
        let mut next = Instant::now();
        let mut failed = false;
        loop {
            // An unreadable file keeps the last known group.
            if let Ok(Some(c)) = Config::read() {
                let wanted = (c.outage_region, c.outage_group);
                if wanted != current {
                    current = wanted;
                    next = Instant::now();
                    failed = false;
                }
            }
            let (region, group) = &current;
            if !group.is_empty() && Instant::now() >= next {
                let result = refresh(region, group);
                next = Instant::now() + if result.is_ok() { REFRESH } else { RETRY };
                match result {
                    Ok(()) => failed = false,
                    // Once per outage of the source, not every retry.
                    Err(e) if !failed => {
                        log(&format!("не вдалося оновити графік відключень: {e}"));
                        failed = true;
                    }
                    Err(_) => {}
                }
            }
            thread::sleep(Duration::from_secs(5));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Hours as in the source: `yes` except the given ones.
    fn hours(set: &[(u32, &str)]) -> Value {
        let mut h: Value = (1..=24).map(|h| (h.to_string(), json!("yes"))).collect();
        for (k, v) in set {
            h[k.to_string()] = json!(v);
        }
        h
    }

    #[test]
    fn reads_the_source() {
        // Group 3.2 on 2026-12-23: 6:00-11:30 and 18:00-22:00.
        let mut set: Vec<(u32, &str)> = (7..=11).chain(19..=22).map(|h| (h, "no")).collect();
        set.extend([(12, "first"), (24, "msecond")]);
        let json = json!({"fact": {
            "update": "23.12.2026 09:24",
            "data": {"1797976800": {"GPV3.2": hours(&set)}}
        }});
        let mut s = Schedule::default();
        s.update(&json, "3.2").unwrap();
        let day = &s.days[&20_810];
        assert_eq!(day.off, [(360, 690), (1080, 1320)]);
        assert_eq!(day.maybe, [(1410, 1440)]);
        assert_eq!(s.updated, "23.12.2026 09:24");
        assert!(s.update(&json, "9.9").is_err());
        assert!(s.update(&json!({}), "3.2").is_err());
        assert_eq!(s.days.len(), 1);
    }

    #[test]
    fn tells_what_comes_next() {
        let day = |off: &[Range]| Day {
            off: off.to_vec(),
            ..Day::default()
        };
        let mut s = Schedule::default();
        assert_eq!(s.at(1, 0), None);
        s.days.insert(1, day(&[(360, 690), (1320, 1440)]));
        assert_eq!(s.at(1, 0), Some((false, Some(360))));
        assert_eq!(s.at(1, 360), Some((true, Some(690))));
        assert_eq!(s.at(1, 690), Some((false, Some(1320))));
        // Up to midnight, and tomorrow is not known yet.
        assert_eq!(s.at(1, 1400), Some((true, None)));
        // It goes on past midnight.
        s.days.insert(2, day(&[(0, 120)]));
        assert_eq!(s.at(1, 1400), Some((true, Some(1560))));
        assert_eq!(hm(1560), "02:00");
        assert_eq!(s.at(2, 200), Some((false, None)));
    }

    #[test]
    fn checks_groups() {
        assert!(valid_group("3.2") && valid_group("10.1"));
        assert!(!valid_group("") && !valid_group("3") && !valid_group("3.x"));
    }

    /// Needs the network: `cargo test live_source -- --ignored`.
    #[test]
    #[ignore]
    fn live_source() {
        let mut s = Schedule::default();
        s.update(&fetch("kyiv-region").unwrap(), "3.2").unwrap();
        println!("{s:?}");
        assert!(!s.days.is_empty());
    }
}
