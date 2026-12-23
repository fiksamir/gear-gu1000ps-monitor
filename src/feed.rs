//! Keeps data from the web fresh on a thread of its own, so a slow network
//! never holds up watching the UPS.

use std::thread;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::winutil::log;

/// After a failure (no network yet at start, router without power).
const RETRY: Duration = Duration::from_secs(2 * 60);

/// Runs `job` every `every` and right after its settings change. `key` picks
/// those settings; None turns the feed off.
pub fn spawn<K: PartialEq + Send + 'static>(
    what: &'static str,
    every: Duration,
    key: fn(Config) -> Option<K>,
    job: fn(&K) -> Result<(), String>,
) {
    thread::spawn(move || {
        let mut current: Option<K> = None;
        let mut next = Instant::now();
        let mut failed = false;
        loop {
            // An unreadable file keeps the last known settings.
            if let Ok(Some(c)) = Config::read() {
                let wanted = key(c);
                if wanted != current {
                    current = wanted;
                    next = Instant::now();
                    failed = false;
                }
            }
            if let Some(k) = current.as_ref().filter(|_| Instant::now() >= next) {
                let result = job(k);
                next = Instant::now() + if result.is_ok() { every } else { RETRY };
                match result {
                    Ok(()) => failed = false,
                    // Once per outage of the source, not every retry.
                    Err(e) if !failed => {
                        log(&format!("не вдалося оновити {what}: {e}"));
                        failed = true;
                    }
                    Err(_) => {}
                }
            }
            thread::sleep(Duration::from_secs(5));
        }
    });
}
