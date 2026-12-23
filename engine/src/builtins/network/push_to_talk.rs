//! Push-to-talk: holds the configured key on key-down and releases it on key-up, with a 60 s safety timeout
//! so a phone disconnect mid-hold never leaves the key stuck down.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::task::JoinHandle;

pub const ACTION: Builtin = Builtin {
    id: "push-to-talk",
    name: "Push to talk",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

const SAFETY_TIMEOUT: Duration = Duration::from_secs(60);

fn timers() -> &'static Mutex<HashMap<u16, JoinHandle<()>>> {
    static TIMERS: OnceLock<Mutex<HashMap<u16, JoinHandle<()>>>> = OnceLock::new();
    TIMERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "key",
            "type": "enum",
            "label": "Hold key",
            "default": "space",
            "options": [
                {"value": "space", "label": "Space"},
                {"value": "grave", "label": "` (Backtick)"},
                {"value": "m", "label": "M"},
                {"value": "v", "label": "V"},
                {"value": "f13", "label": "F13"},
                {"value": "f14", "label": "F14"},
                {"value": "f15", "label": "F15"}
            ]
        }],
        "Icon": "microphone"
    })
}

fn key_code(settings: &Value) -> Result<u16> {
    match settings
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("space")
    {
        "space" => Ok(49),
        "grave" => Ok(50),
        "m" => Ok(46),
        "v" => Ok(9),
        "f13" => Ok(105),
        "f14" => Ok(107),
        "f15" => Ok(113),
        other => bail!("unsupported push-to-talk key: {other:?}"),
    }
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(down(settings))
}

async fn down(settings: &Value) -> Result<()> {
    let code = key_code(settings)?;
    crate::computer::key_state(code, 0, true)?;
    let handle = tokio::spawn(async move {
        tokio::time::sleep(SAFETY_TIMEOUT).await;
        let _ = crate::computer::key_state(code, 0, false);
        if let Ok(mut map) = timers().lock() {
            map.remove(&code);
        }
    });
    if let Ok(mut map) = timers().lock()
        && let Some(prev) = map.insert(code, handle)
    {
        prev.abort();
    }
    Ok(())
}

/// Releases the held push-to-talk key and cancels its safety auto-release timer.
pub async fn release(settings: &Value) -> Result<()> {
    let code = key_code(settings)?;
    if let Ok(mut map) = timers().lock()
        && let Some(prev) = map.remove(&code)
    {
        prev.abort();
    }
    crate::computer::key_state(code, 0, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_valid_keys_and_rejects_unknown() {
        assert_eq!(key_code(&json!({})).unwrap(), 49);
        assert_eq!(key_code(&json!({"key": "grave"})).unwrap(), 50);
        assert_eq!(key_code(&json!({"key": "m"})).unwrap(), 46);
        assert_eq!(key_code(&json!({"key": "v"})).unwrap(), 9);
        assert_eq!(key_code(&json!({"key": "f13"})).unwrap(), 105);
        assert!(key_code(&json!({"key": "ctrl"})).is_err());
    }
}
