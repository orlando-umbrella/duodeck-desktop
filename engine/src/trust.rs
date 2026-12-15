//! Finds out when macOS has granted Accessibility but this running engine does not see it.
//!
//! `computer.rs` samples `AXIsProcessTrusted` once a second, which normally shows a new grant at once. When
//! it keeps saying no, a short-lived copy of the engine answers the same question with nothing cached:
//! macOS attributes it to the engine (its parent), so "yes" there and "no" here means a restart is all
//! that is missing. The menu-bar app reads the result in `status` and restarts the engine.
//! The check runs for two minutes after the permission prompt and while the settings window is open.
use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const PROBE_ARG: &str = "--accessibility-probe";
const WATCH_AFTER_PROMPT: Duration = Duration::from_secs(120);
/// The app polls `status` every 2 s; the window counts as open this long after a poll that said so.
const WINDOW_SEEN: Duration = Duration::from_secs(6);
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// With only the window open and nothing pointing at a grant, ask less often.
const CHECK_EVERY_IDLE: Duration = Duration::from_secs(10);
/// Fresh "yes" answers in a row before a restart is called for: this process may be about to notice.
const CONFIRM: u8 = 2;

#[derive(Default)]
struct Watch {
    prompted: Option<Instant>,
    window: Option<Instant>,
    checked: Option<Instant>,
    granted_elsewhere: u8,
}
impl Watch {
    /// Whether to ask a fresh process now; `trusted` is what this process sees.
    fn due(&mut self, trusted: bool, now: Instant) -> bool {
        let within = |at: Option<Instant>, limit| at.is_some_and(|at| now - at < limit);
        if trusted {
            self.granted_elsewhere = 0;
            self.checked = None;
            return false;
        }
        let every = if within(self.prompted, WATCH_AFTER_PROMPT) {
            CHECK_EVERY
        } else if !within(self.window, WINDOW_SEEN) {
            return false;
        } else if self.granted_elsewhere > 0 {
            CHECK_EVERY
        } else {
            CHECK_EVERY_IDLE
        };
        if within(self.checked, every) {
            return false;
        }
        self.checked = Some(now);
        true
    }
    /// The fresh process's answer; `None` when it gave none.
    fn answer(&mut self, fresh: Option<bool>) {
        match fresh {
            Some(true) => self.granted_elsewhere = self.granted_elsewhere.saturating_add(1),
            Some(false) => self.granted_elsewhere = 0,
            None => {}
        }
    }
    fn restart_needed(&self) -> bool {
        self.granted_elsewhere >= CONFIRM
    }
}

static WATCH: LazyLock<Mutex<Watch>> = LazyLock::new(Default::default);

/// macOS's permission prompt is being shown.
pub fn prompted() {
    let mut watch = WATCH.lock().unwrap();
    watch.prompted = Some(Instant::now());
    watch.checked = None;
}
pub fn window_open() {
    WATCH.lock().unwrap().window = Some(Instant::now());
}
pub fn restart_needed() -> bool {
    WATCH.lock().unwrap().restart_needed()
}

pub async fn run() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let trusted = crate::computer::accessibility_sample();
        let due = WATCH.lock().unwrap().due(trusted, Instant::now());
        if due {
            let fresh = probe().await;
            WATCH.lock().unwrap().answer(fresh);
        }
    }
}
async fn probe() -> Option<bool> {
    let child = tokio::process::Command::new(std::env::current_exe().ok()?)
        .arg(PROBE_ARG)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(5), child)
        .await
        .ok()?
        .ok()?;
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn checks_every_two_seconds_for_two_minutes_after_the_prompt() {
        let start = Instant::now();
        let mut watch = Watch::default();
        assert!(!watch.due(false, start), "nobody asked for the permission");
        watch.prompted = Some(start);
        let checks = (0..300).filter(|s| watch.due(false, at(start, *s))).count();
        assert_eq!(checks, 60);
    }

    #[test]
    fn checks_while_the_window_is_open_and_stops_when_it_closes() {
        let start = Instant::now();
        let mut watch = Watch::default();
        let mut checks = 0;
        for s in 0..60 {
            if s <= 30 {
                watch.window = Some(at(start, s));
            }
            checks += usize::from(watch.due(false, at(start, s)));
        }
        assert_eq!(checks, 4); // 0, 10, 20, 30
    }

    #[test]
    fn a_restart_needs_two_fresh_yes_answers_in_a_row() {
        let mut watch = Watch::default();
        watch.answer(Some(true));
        assert!(!watch.restart_needed());
        watch.answer(Some(false));
        watch.answer(Some(true));
        assert!(!watch.restart_needed());
        watch.answer(None);
        assert!(!watch.restart_needed());
        watch.answer(Some(true));
        assert!(watch.restart_needed());
    }

    #[test]
    fn a_grant_this_process_sees_ends_the_watch() {
        let start = Instant::now();
        let mut watch = Watch {
            prompted: Some(start),
            granted_elsewhere: CONFIRM,
            ..Default::default()
        };
        assert!(!watch.due(true, at(start, 1)));
        assert!(!watch.restart_needed());
    }
}
