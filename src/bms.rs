//! What the BMS of the inverter's battery says, read over Wi-Fi from a board
//! next to it (see `firmware/`). Kept in `%ProgramData%\GearUps\bms.json`.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::feed;
use crate::snapshot::unix_now;
use crate::winutil::data_dir;

const REFRESH: Duration = Duration::from_secs(60);
/// A reading older than this no longer tells the present charge.
pub const FRESH_SECS: u64 = 5 * 60;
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

fn update(host: &String) -> Result<(), String> {
    let mut answer = crate::telegram::agent(Duration::from_secs(15))
        .get(format!("http://{host}/"))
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
    bms.save().map_err(|e| e.to_string())?;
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
        |c| Some(c.inverter_bms_host).filter(|h| !h.is_empty()),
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
