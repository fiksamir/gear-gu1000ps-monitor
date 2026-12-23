//! Actual power cuts as told by a public Telegram channel of a SvitloBot
//! ("Світло зникло" / "Світло зʼявилося"), read from its web preview without
//! an account. They fill in the time when the PC was off and the UPS could
//! not be asked. Kept in `%ProgramData%\GearUps\channel.json`.

use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::events::parse_time;
use crate::snapshot::unix_now;
use crate::supply::Period;
use crate::winutil::{data_dir, log};

const REFRESH: Duration = Duration::from_secs(5 * 60);
/// How far back the first fetch goes, and a limit on its pages.
const BACKFILL_SECS: u64 = 31 * 86_400;
const MAX_PAGES: usize = 40;
/// Durations in posts are whole minutes: closer than this is the same moment.
const SNAP_SECS: u64 = 150;

/// One post: the power came on or went off at `t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub id: u64,
    pub t: u64,
    pub on: bool,
    /// How long the opposite state had lasted, as the post says.
    pub lasted: Option<u64>,
}

/// The power was on or off all through `from..to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Light {
    pub from: u64,
    pub to: u64,
    pub on: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    pub name: String,
    /// When the channel was last read: its latest state held until then.
    pub checked: u64,
    /// Oldest first.
    pub posts: Vec<Post>,
}

pub fn path() -> PathBuf {
    data_dir().join("channel.json")
}

/// The bare name out of what people paste: "@name", "https://t.me/s/name".
/// Empty if that is no channel name.
pub fn clean_name(text: &str) -> String {
    let name = text.trim().trim_end_matches('/');
    let name = name
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('@');
    let ok = (4..=32).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if ok {
        name.into()
    } else {
        String::new()
    }
}

impl Channel {
    pub fn load() -> Option<Channel> {
        serde_json::from_str(&fs::read_to_string(path()).ok()?).ok()
    }

    fn save(&self) -> std::io::Result<()> {
        // Through a second file: the window may be reading this one.
        let tmp = path().with_extension("tmp");
        fs::write(&tmp, serde_json::to_string(self)?)?;
        fs::rename(tmp, path())
    }

    /// What the posts say about the power over time, without overlaps. Where
    /// a missed post leaves it open, there is nothing.
    pub fn lights(&self) -> Vec<Light> {
        let mut out: Vec<Light> = Vec::new();
        let mut add = |from: u64, to: u64, on: bool| {
            if from < to {
                out.push(Light { from, to, on });
            }
        };
        let mut prev: Option<&Post> = None;
        for p in &self.posts {
            let was = !p.on;
            let start = p.lasted.map(|d| p.t.saturating_sub(d));
            match (prev, start) {
                (None, Some(s)) => add(s, p.t, was),
                (None, None) => {}
                (Some(q), s) => {
                    // Without a duration only a post of the opposite kind
                    // tells since when.
                    let s = s.unwrap_or(if q.on == was { q.t } else { p.t });
                    let s = if s <= q.t + SNAP_SECS { q.t } else { s };
                    // The state after `q` lasted until this one began, unless
                    // both are the same and a change between them was missed.
                    if q.on != was {
                        add(q.t, s, q.on);
                    }
                    add(s, p.t, was);
                }
            }
            prev = Some(p);
        }
        if let Some(q) = prev {
            add(q.t, self.checked, q.on);
        }
        out
    }
}

/// The parts of `lights` between `from` and `to` that no period covers.
pub fn fill(periods: &[Period], lights: &[Light], from: u64, to: u64) -> Vec<Light> {
    let mut out = Vec::new();
    for l in lights.iter().filter(|l| l.to > from && l.from < to) {
        let (mut at, end) = (l.from.max(from), l.to.min(to));
        let first = periods.partition_point(|p| p.to <= at);
        for p in periods[first..].iter().take_while(|p| p.from < end) {
            if p.from > at {
                out.push(Light {
                    from: at,
                    to: p.from,
                    on: l.on,
                });
            }
            at = at.max(p.to);
        }
        if at < end {
            out.push(Light {
                from: at,
                to: end,
                on: l.on,
            });
        }
    }
    out
}

/// "4 год 45 хв" in seconds.
fn duration(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace().peekable();
    let mut sum = None;
    while let Some(w) = words.next() {
        let Ok(n) = w.parse::<u64>() else { continue };
        let unit = match words.peek() {
            Some(u) if u.starts_with("дн") || u.starts_with("ден") || u.starts_with("діб") => {
                86_400
            }
            Some(u) if u.starts_with("год") => 3_600,
            Some(u) if u.starts_with("хв") => 60,
            Some(u) if u.starts_with("с") => 1,
            _ => continue,
        };
        sum = Some(sum.unwrap_or(0) + n * unit);
    }
    sum
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &text[text.find(start)? + start.len()..];
    rest.get(..rest.find(end)?)
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => {
                tag = true;
                out.push(' ');
            }
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Power posts of a preview page, and the lowest id of any post on it.
fn parse_page(html: &str) -> (Vec<Post>, Option<u64>) {
    let mut posts = Vec::new();
    let mut lowest: Option<u64> = None;
    for m in html.split("tgme_widget_message_wrap").skip(1) {
        let Some(id) = between(m, "data-post=\"", "\"")
            .and_then(|p| p.rsplit('/').next()?.parse::<u64>().ok())
        else {
            continue;
        };
        lowest = Some(lowest.map_or(id, |l| l.min(id)));
        let Some(text) = between(m, "js-message_text\"", "</div>").map(strip_tags) else {
            continue;
        };
        // The apostrophe in "зʼявилося" comes in several kinds.
        let on = match (text.contains("Світло зникло"), text.contains("явилося"))
        {
            (true, false) => false,
            (false, true) if text.contains("Світло з") => true,
            _ => continue,
        };
        // Always in UTC: 2026-12-18T08:42:33+00:00.
        let t = between(m, "datetime=\"", "\"")
            .and_then(|d| parse_time(&d.get(..19)?.replace('T', " ")))
            .and_then(|t| u64::try_from(t).ok());
        let Some(t) = t else { continue };
        let said = ["Не було", "Воно було"]
            .iter()
            .find_map(|k| text.split_once(k))
            .map(|(_, rest)| rest);
        posts.push(Post {
            id,
            t,
            on,
            lasted: said.and_then(duration),
        });
    }
    (posts, lowest)
}

fn fetch(name: &str, before: Option<u64>) -> Result<String, String> {
    let mut url = format!("https://t.me/s/{name}");
    if let Some(id) = before {
        url += &format!("?before={id}");
    }
    let mut reply = crate::telegram::agent(Duration::from_secs(20))
        .get(&url)
        .call()
        .map_err(|e| e.to_string())?;
    if reply.status() != 200 {
        return Err(format!("відповідь {}", reply.status()));
    }
    reply.body_mut().read_to_string().map_err(|e| e.to_string())
}

/// Reads pages from the newest back to the known posts.
fn refresh(name: &String) -> Result<(), String> {
    let mut ch = Channel::load()
        .filter(|c| c.name == *name)
        .unwrap_or_default();
    ch.name.clone_from(name);
    let known = ch.posts.last().map(|p| p.id);
    let now = unix_now();
    let mut new: Vec<Post> = Vec::new();
    let mut before = None;
    for page in 0..MAX_PAGES {
        if page > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let (posts, lowest) = parse_page(&fetch(name, before)?);
        let Some(lowest) = lowest else {
            if page == 0 {
                return Err(format!("у каналі {name} не видно повідомлень"));
            }
            break;
        };
        let oldest = posts.iter().map(|p| p.t).min();
        new.extend(posts.into_iter().filter(|p| known.is_none_or(|k| p.id > k)));
        let done = match known {
            Some(k) => lowest <= k,
            None => oldest.is_some_and(|t| t + BACKFILL_SECS < now),
        };
        if done || lowest <= 1 || before == Some(lowest) {
            break;
        }
        before = Some(lowest);
    }
    new.sort_by_key(|p| p.id);
    new.dedup_by_key(|p| p.id);
    if known.is_none() {
        log(&format!(
            "канал {name}: прочитано повідомлень про світло: {}",
            new.len()
        ));
    }
    ch.posts.extend(new);
    ch.checked = now;
    ch.save().map_err(|e| e.to_string())
}

/// Keeps `channel.json` fresh while a channel is set.
pub fn spawn() {
    crate::feed::spawn(
        "відключення з каналу",
        REFRESH,
        |c| Some(c.outage_channel).filter(|n| !n.is_empty()),
        refresh,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supply::Source;

    fn post(id: u64, t: u64, on: bool, lasted: Option<u64>) -> Post {
        Post { id, t, on, lasted }
    }

    fn light(from: u64, to: u64, on: bool) -> Light {
        Light { from, to, on }
    }

    #[test]
    fn reads_a_page() {
        let msg = |id: u32, text: &str, time: &str| {
            format!(
                "<div class=\"tgme_widget_message_wrap\"><div data-post=\"abcd/{id}\">\
                 <div class=\"tgme_widget_message_text js-message_text\" dir=\"auto\">{text}</div>\
                 <time datetime=\"{time}\"></time></div></div>"
            )
        };
        let page = [
            "<html>".to_string(),
            msg(
                5,
                "<b>🗓️Графік відключень, 3.2 група</b>",
                "2026-12-18T07:00:00+00:00",
            ),
            msg(
                7,
                "🔴 10:42 <b>Світло зникло</b><br/>🕓 Воно було 14 год 43 хв",
                "2026-12-18T08:42:33+00:00",
            ),
            msg(
                9,
                "🟢 15:28 Світло зʼявилося<br/>⏱ Не було 4 год 45 хв",
                "2026-12-18T13:28:27+00:00",
            ),
        ]
        .concat();
        let (posts, lowest) = parse_page(&page);
        assert_eq!(lowest, Some(5));
        let off = 1_797_583_353;
        assert_eq!(
            posts,
            [
                post(7, off, false, Some(52_980)),
                post(9, off + 17_154, true, Some(17_100))
            ]
        );
        assert_eq!(parse_page("<html></html>"), (vec![], None));
    }

    #[test]
    fn posts_become_stretches() {
        let ch = Channel {
            name: "abcd".into(),
            checked: 90_000,
            posts: vec![
                post(1, 10_000, false, Some(6_000)),
                // A minute short of the previous post: the same moment.
                post(2, 20_000, true, Some(9_940)),
                // The "off" post before this one was missed.
                post(3, 40_000, true, Some(1_200)),
                // Two were missed, the first of them at an unknown time.
                post(4, 80_000, false, Some(10_000)),
            ],
        };
        assert_eq!(
            ch.lights(),
            [
                light(4_000, 10_000, true),
                light(10_000, 20_000, false),
                light(20_000, 38_800, true),
                light(38_800, 40_000, false),
                light(70_000, 80_000, true),
                light(80_000, 90_000, false),
            ]
        );
    }

    #[test]
    fn fills_only_what_the_ups_did_not_see() {
        let p = |from, to| Period {
            from,
            to,
            source: Source::Mains,
        };
        let lights = [light(0, 100, true), light(100, 300, false)];
        assert_eq!(
            fill(&[p(20, 50), p(90, 150), p(150, 200)], &lights, 10, 250),
            [
                light(10, 20, true),
                light(50, 90, true),
                light(200, 250, false)
            ]
        );
        assert_eq!(fill(&[], &lights, 0, 300), lights);
    }

    #[test]
    fn cleans_pasted_names() {
        for s in ["@abc_1", "https://t.me/s/abc_1", " t.me/abc_1/ ", "abc_1"] {
            assert_eq!(clean_name(s), "abc_1");
        }
        assert_eq!(clean_name("a b?c"), "");
    }

    /// Needs the network: `cargo test live_channel -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_channel() {
        let (posts, lowest) = parse_page(&fetch("svitlobot_ozernyi_gai", None).unwrap());
        println!("{lowest:?} {posts:?}");
        assert!(posts.iter().all(|p| p.lasted.is_some()) && !posts.is_empty());
    }
}
