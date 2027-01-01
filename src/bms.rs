//! What the BMS of the inverter's battery says, read over Wi-Fi from a board
//! next to it (see `firmware/`). Kept in `%ProgramData%\GearUps\bms.json`;
//! every reading also goes to `bms-history.csv` for the charts, which at
//! `MAX_BYTES` becomes `bms-history.csv.old`. Line format:
//! `unix_secs,pct,volts,amps,temp_c`, the last one empty without a sensor.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::feed;
use crate::history::read_from;
use crate::snapshot::unix_now;
use crate::winutil::data_dir;

const REFRESH: Duration = Duration::from_secs(60);
/// A reading older than this no longer tells the present charge.
pub const FRESH_SECS: u64 = 5 * 60;
/// More than half a year of readings, even if the board is never off.
const MAX_BYTES: u64 = 8_000_000;
/// The age of a reading comes in whole seconds: closer than this is the same.
const SAME_SECS: u64 = 3;
/// Less current than this is none: neither charging nor discharging.
pub const IDLE_A: f32 = 0.2;

/// The one battery the BMS sits in, as the board tells it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Battery {
    pub pct: u8,
    pub volts: f32,
    /// Positive while charging.
    pub amps: f32,
    pub left_ah: f32,
    pub full_ah: f32,
    pub cycles: u32,
    /// A bit per cell being balanced.
    #[serde(default)]
    pub balancing: u32,
    /// What has tripped, see `protections`.
    pub protection: u16,
    pub charge_on: bool,
    pub discharge_on: bool,
    #[serde(default)]
    pub temps_c: Vec<f32>,
    #[serde(default)]
    pub cells_mv: Vec<u16>,
    /// How well the board hears the BMS, dBm.
    #[serde(default)]
    pub rssi: i32,
}

/// One reading in the history.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub t: u64,
    pub pct: f32,
    pub volts: f32,
    /// Positive while charging.
    pub amps: f32,
    /// NaN without a sensor.
    pub temp_c: f32,
}

impl Point {
    fn of(b: &Bms) -> Point {
        Point {
            t: b.read_at,
            pct: b.battery.pct as f32,
            volts: b.battery.volts,
            amps: b.battery.amps,
            temp_c: b.battery.temps_c.first().copied().unwrap_or(f32::NAN),
        }
    }

    fn to_line(self) -> String {
        let temp = if self.temp_c.is_finite() {
            format!("{:.1}", self.temp_c)
        } else {
            String::new()
        };
        format!(
            "{},{:.0},{:.2},{:.2},{temp}\n",
            self.t, self.pct, self.volts, self.amps
        )
    }

    fn parse(line: &str) -> Option<Point> {
        let mut f = line.trim().split(',');
        let mut next = || f.next();
        Some(Point {
            t: next()?.parse().ok()?,
            pct: next()?.parse().ok()?,
            volts: next()?.parse().ok()?,
            amps: next()?.parse().ok()?,
            temp_c: next().and_then(|v| v.parse().ok()).unwrap_or(f32::NAN),
        })
    }
}

fn history_path() -> PathBuf {
    data_dir().join("bms-history.csv")
}

fn old_history_path() -> PathBuf {
    data_dir().join("bms-history.csv.old")
}

/// Appends a reading. Without it only the charts are poorer, so errors are
/// ignored.
fn append(p: Point) {
    let path = history_path();
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&path, old_history_path());
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(p.to_line().as_bytes());
    }
}

/// Adds what was appended to the history since `offset`; reloads everything
/// after a rotation. Returns true if `points` changed.
pub fn follow(offset: &mut u64, points: &mut Vec<Point>) -> bool {
    let path = history_path();
    let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if len == *offset {
        return false;
    }
    if len < *offset || *offset == 0 {
        *offset = 0;
        points.clear();
        let _ = read_from(&old_history_path(), 0, Point::parse, points);
    }
    if let Ok(read) = read_from(&path, *offset, Point::parse, points) {
        *offset += read;
    }
    true
}

/// The board's answer. Nulls until it has reached the BMS.
#[derive(Deserialize)]
struct Answer {
    battery: Option<Battery>,
    age_s: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bms {
    /// The board it came from.
    pub host: String,
    /// When the BMS was read (unix); 0 = never.
    pub read_at: u64,
    pub battery: Battery,
}

pub fn path() -> PathBuf {
    data_dir().join("bms.json")
}

/// The bare address out of what people paste: "http://gear-bms.local/".
/// Empty if that is no address.
pub fn clean_host(text: &str) -> String {
    let host = text.trim();
    let host = host.strip_prefix("http://").unwrap_or(host);
    let host = host.split('/').next().unwrap_or("");
    let ok = host.len() <= 100
        && host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host.ends_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b));
    if ok {
        host.to_ascii_lowercase()
    } else {
        String::new()
    }
}

impl Bms {
    /// The last reading of the configured board, however old.
    pub fn load(cfg: &Config) -> Option<Bms> {
        Bms::load_any().filter(|b| b.is_of(cfg))
    }

    pub fn load_any() -> Option<Bms> {
        serde_json::from_str(&fs::read_to_string(path()).ok()?).ok()
    }

    pub fn is_of(&self, cfg: &Config) -> bool {
        self.read_at > 0 && !self.host.is_empty() && self.host == cfg.inverter_bms_host
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        self.read_at + FRESH_SECS >= now
    }

    fn save(&self) -> std::io::Result<()> {
        // Through a second file: the window may be reading this one.
        let tmp = path().with_extension("tmp");
        fs::write(&tmp, serde_json::to_string(self)?)?;
        fs::rename(tmp, path())
    }
}

impl Battery {
    /// Names of the protections that have tripped.
    pub fn protections(&self) -> Vec<&'static str> {
        const NAMES: [&str; 13] = [
            "зависока напруга комірки",
            "занизька напруга комірки",
            "зависока напруга акумулятора",
            "занизька напруга акумулятора",
            "перегрів під час заряджання",
            "захолодно для заряджання",
            "перегрів під час розряджання",
            "захолодно для розряджання",
            "завеликий струм заряджання",
            "завеликий струм розряджання",
            "коротке замикання",
            "несправність вимірювальної мікросхеми",
            "ключі вимкнено програмно",
        ];
        NAMES
            .iter()
            .enumerate()
            .filter(|(i, _)| self.protection & (1 << i) != 0)
            .map(|(_, name)| *name)
            .collect()
    }
}

fn parse(text: &str, host: &str, now: u64) -> Result<Bms, String> {
    let a: Answer =
        serde_json::from_str(text).map_err(|e| format!("незрозуміла відповідь: {e}"))?;
    let (Some(battery), Some(age)) = (a.battery, a.age_s) else {
        return Err("плата ще не прочитала BMS".into());
    };
    if battery.pct > 100 {
        return Err(format!("неможливий заряд: {} %", battery.pct));
    }
    Ok(Bms {
        host: host.into(),
        read_at: now.saturating_sub(age),
        battery,
    })
}

/// What to ask the board. While the PC runs the Telegram bot it says so: silent
/// for long, it leaves the bot to the board.
fn url(host: &str, bot: bool) -> String {
    format!("http://{host}/{}", if bot { "?bot=1" } else { "" })
}

fn update((host, bot): &(String, bool)) -> Result<(), String> {
    let mut answer = crate::telegram::agent(Duration::from_secs(15))
        .get(url(host, *bot))
        .call()
        .map_err(|e| e.to_string())?;
    if !answer.status().is_success() {
        return Err(format!("відповідь {}", answer.status()));
    }
    let text = answer
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let bms = parse(&text, host, unix_now())?;
    let known = Bms::load_any()
        .is_some_and(|b| b.host == bms.host && b.read_at.abs_diff(bms.read_at) <= SAME_SECS);
    bms.save().map_err(|e| e.to_string())?;
    if !known {
        append(Point::of(&bms));
    }
    if bms.is_fresh(unix_now()) {
        Ok(())
    } else {
        Err("плата давно не чує BMS".into())
    }
}

/// Keeps the file fresh while a board is configured.
pub fn spawn() {
    feed::spawn(
        "дані BMS інвертора",
        REFRESH,
        |c| {
            let bot = !c.telegram_token.0.is_empty();
            Some((c.inverter_bms_host, bot)).filter(|k| !k.0.is_empty())
        },
        update,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"battery":{"pct":99,"volts":13.54,"amps":-1.50,"left_ah":97.51,
        "full_ah":100.00,"cycles":177,"balancing":0,"protection":0,"charge_on":true,
        "discharge_on":true,"cells":4,"temps_c":[19.2],"cells_mv":[3384,3387,3384,3385],
        "rssi":-88},"age_s":11}"#;

    #[test]
    fn reads_the_board() {
        let b = parse(ANSWER, "gear-bms.local", 1_000).unwrap();
        assert_eq!((b.read_at, b.battery.pct, b.battery.amps), (989, 99, -1.5));
        assert_eq!(b.battery.cells_mv, [3384, 3387, 3384, 3385]);
        assert!(b.is_fresh(989 + FRESH_SECS) && !b.is_fresh(990 + FRESH_SECS));
        // Its own file reads back the same.
        let text = serde_json::to_string(&b).unwrap();
        assert_eq!(serde_json::from_str::<Bms>(&text).unwrap(), b);
    }

    #[test]
    fn tells_the_board_who_runs_the_bot() {
        assert_eq!(url("gear-bms.local", true), "http://gear-bms.local/?bot=1");
        assert_eq!(url("gear-bms.local", false), "http://gear-bms.local/");
    }

    #[test]
    fn refuses_what_is_no_reading() {
        assert!(parse(r#"{"battery":null,"age_s":null}"#, "h", 1).is_err());
        assert!(parse("<html>", "h", 1).is_err());
        assert!(parse(&ANSWER.replace(":99,", ":130,"), "h", 1).is_err());
    }

    #[test]
    fn belongs_to_the_configured_board() {
        let b = parse(ANSWER, "gear-bms.local", 1_000).unwrap();
        let mut cfg = Config::default();
        assert!(!b.is_of(&cfg) && !Bms::default().is_of(&cfg));
        cfg.inverter_bms_host = "gear-bms.local".into();
        assert!(b.is_of(&cfg));
    }

    #[test]
    fn history_lines_round_trip() {
        let mut b = parse(ANSWER, "h", 1_000).unwrap();
        let p = Point::of(&b);
        assert_eq!(p.to_line(), "989,99,13.54,-1.50,19.2\n");
        assert_eq!(Point::parse(&p.to_line()), Some(p));
        b.battery.temps_c.clear();
        let bare = Point::parse(&Point::of(&b).to_line()).unwrap();
        assert!(bare.temp_c.is_nan() && bare.amps == -1.5);
        assert_eq!(Point::parse("989,99"), None);
    }

    #[test]
    fn cleans_the_address() {
        assert_eq!(
            clean_host(" http://Gear-BMS.local/debug "),
            "gear-bms.local"
        );
        assert_eq!(clean_host("192.168.0.105:80"), "192.168.0.105:80");
        for bad in ["", "https://x", "a b", "user@host", "-x"] {
            assert_eq!(clean_host(bad), "", "{bad}");
        }
    }

    #[test]
    fn names_the_protections() {
        let b = Battery {
            protection: 0b100_0000_0010,
            ..Battery::default()
        };
        assert_eq!(
            b.protections(),
            ["занизька напруга комірки", "коротке замикання"]
        );
    }
}
