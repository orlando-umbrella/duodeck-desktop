//! Keeps a Windows PC awake indefinitely or for a timed duration (15m / 1h / 4h) via `SetThreadExecutionState`.
//! Mac already ships the first-party `com.duodeck.keepawake` plugin.
use crate::builtins::{Builtin, KEY};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "keep-awake",
    name: "Keep computer awake",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "minutes",
            "type": "enum",
            "label": "Duration",
            "default": "0",
            "options": [
                {"value": "0", "label": "Until pressed again"},
                {"value": "15", "label": "15 minutes"},
                {"value": "60", "label": "1 hour"},
                {"value": "240", "label": "4 hours"}
            ]
        }],
        "Icon": "coffee",
        "Live": "onoff"
    })
}

/// Parses duration in minutes (0 = indefinite toggle).
pub fn parse_minutes(settings: &Value) -> Result<u64> {
    match settings.get("minutes") {
        None | Some(Value::Null) => Ok(0),
        Some(Value::String(s)) => s
            .parse::<u64>()
            .map_err(|_| anyhow::anyhow!("minutes must be a non-negative integer"))
            .and_then(|m| {
                if m <= 1440 {
                    Ok(m)
                } else {
                    bail!("minutes must be <= 1440")
                }
            }),
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|m| *m <= 1440)
            .ok_or_else(|| anyhow::anyhow!("minutes must be 0..=1440")),
        Some(_) => bail!("minutes must be a number or string"),
    }
}

#[derive(Default)]
struct State {
    active: bool,
    until: Option<Instant>,
    worker_started: bool,
}

static HOLDER: (Mutex<State>, Condvar) = (
    Mutex::new(State {
        active: false,
        until: None,
        worker_started: false,
    }),
    Condvar::new(),
);

/// Current keep-awake state for the live tile: `(active, remaining_seconds)`.
pub fn status() -> (bool, Option<u64>) {
    let mut state = HOLDER.0.lock().unwrap_or_else(|e| e.into_inner());
    if state.active
        && let Some(until) = state.until
    {
        let now = Instant::now();
        if now >= until {
            state.active = false;
            state.until = None;
            HOLDER.1.notify_all();
        } else {
            return (true, Some((until - now).as_secs()));
        }
    }
    (state.active, None)
}

/// Formats remaining seconds cleanly for the tile's detail line.
pub fn format_remaining(active: bool, remaining_secs: Option<u64>) -> String {
    if !active {
        return "Off".into();
    }
    let Some(secs) = remaining_secs else {
        return "Awake".into();
    };
    let mins = secs.div_ceil(60);
    if mins >= 60 {
        format!("{}h {}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

fn toggle(minutes: u64) {
    let mut state = HOLDER.0.lock().unwrap_or_else(|e| e.into_inner());
    if state.active {
        state.active = false;
        state.until = None;
    } else {
        state.active = true;
        state.until = (minutes > 0).then(|| Instant::now() + Duration::from_secs(minutes * 60));
        if !state.worker_started {
            state.worker_started = true;
            let _ = std::thread::Builder::new()
                .name("duodeck-keep-awake".into())
                .spawn(worker);
        }
    }
    HOLDER.1.notify_all();
    crate::tiles::WAKE.notify_one();
}

/// Dedicated OS thread: `SetThreadExecutionState` applies to the calling thread for as long as it lives.
fn worker() {
    let mut held = false;
    let mut state = HOLDER.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if state.active
            && let Some(until) = state.until
            && Instant::now() >= until
        {
            state.active = false;
            state.until = None;
            crate::tiles::WAKE.notify_one();
        }
        if state.active != held {
            apply_os(state.active);
            held = state.active;
        }
        state = if state.active {
            if let Some(until) = state.until {
                let wait = until.saturating_duration_since(Instant::now());
                HOLDER
                    .1
                    .wait_timeout(state, wait.min(Duration::from_secs(30)))
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            } else {
                HOLDER.1.wait(state).unwrap_or_else(|e| e.into_inner())
            }
        } else {
            HOLDER.1.wait(state).unwrap_or_else(|e| e.into_inner())
        };
    }
}

fn apply_os(active: bool) {
    #[cfg(windows)]
    {
        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        let flags = if active {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe {
            SetThreadExecutionState(flags);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = active;
    }
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let minutes = parse_minutes(settings)?;
    if !cfg!(windows) {
        bail!("keep-awake built-in requires Windows");
    }
    toggle(minutes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_formats_remaining() {
        assert_eq!(parse_minutes(&json!({})).unwrap(), 0);
        assert_eq!(parse_minutes(&json!({"minutes": "15"})).unwrap(), 15);
        assert_eq!(parse_minutes(&json!({"minutes": 60})).unwrap(), 60);
        assert!(parse_minutes(&json!({"minutes": 9999})).is_err());
        assert!(parse_minutes(&json!({"minutes": "bad"})).is_err());

        assert_eq!(format_remaining(false, None), "Off");
        assert_eq!(format_remaining(true, None), "Awake");
        assert_eq!(format_remaining(true, Some(900)), "15m");
        assert_eq!(format_remaining(true, Some(3660)), "1h 1m");
    }
}
