//! What the paired phones are doing, for the menu-bar app's status poll: it installs a downloaded update only in a
//! quiet moment, because that restarts the engine.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// A button held longer than this was lost (the phone moved on without releasing it), not held.
const HOLD_LIMIT: Duration = Duration::from_secs(600);

struct Activity {
    /// The last press, dial turn, dragged level, pointer or key input from a phone; the engine's start before the first one.
    last: Instant,
    /// Buttons that are down, by phone session and name.
    down: HashMap<(String, String), Instant>,
    /// Plugin installs, updates, removals and uploads in progress.
    installs: usize,
}
impl Activity {
    fn new(now: Instant) -> Self {
        Self {
            last: now,
            down: HashMap::new(),
            installs: 0,
        }
    }
    fn button(&mut self, session: &str, name: String, down: bool, now: Instant) {
        self.last = now;
        let key = (session.to_owned(), name);
        if down {
            self.down.insert(key, now);
        } else {
            self.down.remove(&key);
        }
    }
    fn event(&mut self, session: &str, kind: &str, data: &Value, now: Instant) {
        match kind {
            "dial.rotate" | "strip.touch" | "slot.level" => self.last = now,
            "slot.down" | "slot.up" | "key.down" | "key.up" | "dial.down" | "dial.up" => {
                let (control, edge) = kind.split_once('.').unwrap_or((kind, ""));
                let name = format!("{control} {} {}", data["slotId"], data["position"]);
                self.button(session, name, edge == "down", now);
            }
            _ => {}
        }
    }
    fn disconnected(&mut self, session: &str) {
        self.down.retain(|(s, _), _| s != session);
    }
    fn report(&self, modifiers: bool, now: Instant) -> Value {
        let held = modifiers
            || self
                .down
                .values()
                .any(|at| now.saturating_duration_since(*at) < HOLD_LIMIT);
        json!({
            "idleSeconds": now.saturating_duration_since(self.last).as_secs(),
            "held": held,
            "pluginInstall": self.installs > 0,
        })
    }
}

static ACTIVITY: LazyLock<Mutex<Activity>> =
    LazyLock::new(|| Mutex::new(Activity::new(Instant::now())));

/// A pointer or keyboard frame.
pub fn input(session: &str, event: &crate::input::Event) {
    let mut activity = ACTIVITY.lock().unwrap();
    let now = Instant::now();
    match event {
        crate::input::Event::Button { button, down } => {
            activity.button(session, format!("pointer {button:?}"), *down, now);
        }
        _ => activity.last = now,
    }
}
/// Any other message from a phone; only presses, dials and the strip count.
pub fn event(session: &str, kind: &str, data: &Value) {
    let mut activity = ACTIVITY.lock().unwrap();
    activity.event(session, kind, data, Instant::now());
}
pub fn disconnected(session: &str) {
    ACTIVITY.lock().unwrap().disconnected(session);
}
/// For the status poll.
pub fn report() -> Value {
    let modifiers = crate::input::modifiers_held();
    ACTIVITY.lock().unwrap().report(modifiers, Instant::now())
}

/// Held while a plugin request that changes something runs.
pub struct PluginWork(());
pub fn plugin_work(kind: &str) -> Option<PluginWork> {
    if matches!(
        kind,
        "plugin.catalogue" | "plugin.list" | "catalogue.refresh"
    ) {
        return None;
    }
    let mut activity = ACTIVITY.lock().unwrap();
    activity.installs += 1;
    Some(PluginWork(()))
}
impl Drop for PluginWork {
    fn drop(&mut self) {
        let mut activity = ACTIVITY.lock().unwrap();
        activity.installs -= 1;
        // An upload is many short requests: the gaps between them are not idle time.
        activity.last = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_time_counts_from_the_last_input() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut activity = Activity::new(start);
        assert_eq!(activity.report(false, at(40))["idleSeconds"], 40);
        activity.event("a", "dial.rotate", &json!({"slotId":"s"}), at(50));
        activity.event("a", "engine.info", &Value::Null, at(55));
        assert_eq!(
            activity.report(false, at(60)),
            json!({"idleSeconds":10,"held":false,"pluginInstall":false})
        );
        activity.event("a", "slot.level", &Value::Null, at(62));
        assert_eq!(activity.report(false, at(65))["idleSeconds"], 3);
    }

    #[test]
    fn a_held_button_or_modifier_is_reported_until_it_is_released() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let held = |activity: &Activity, s| activity.report(false, at(s))["held"] == true;
        let mut activity = Activity::new(start);
        assert_eq!(activity.report(true, start)["held"], true);
        activity.event("a", "slot.down", &json!({"slotId":"1"}), at(1));
        activity.event("a", "slot.up", &json!({"slotId":"2"}), at(2));
        assert!(held(&activity, 400), "the other key was released");
        activity.event("a", "slot.up", &json!({"slotId":"1"}), at(401));
        assert!(!held(&activity, 402));

        activity.event("a", "key.down", &json!({"position":3}), at(410));
        activity.disconnected("b");
        assert!(held(&activity, 411));
        activity.disconnected("a");
        assert!(!held(&activity, 411));

        activity.button("a", "pointer Left".into(), true, at(500));
        assert!(held(&activity, 1099));
        assert!(!held(&activity, 1100), "a lost release does not last");
    }
}
