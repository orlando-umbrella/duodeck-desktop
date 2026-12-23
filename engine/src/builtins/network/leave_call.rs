//! One-tap panic button to leave the active call in Zoom, Teams, Meet, Discord or Webex.
//! Marked `sensitive: true` because it ends a live call session.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "leave-call",
    name: "Leave call",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: true,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

const CMD: u64 = 1 << 20;
const SHIFT: u64 = 1 << 17;
const OPTION: u64 = 1 << 19;

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "app",
            "type": "enum",
            "label": "Call app",
            "default": "zoom",
            "options": [
                {"value": "zoom", "label": "Zoom"},
                {"value": "teams", "label": "Microsoft Teams"},
                {"value": "meet", "label": "Google Meet (browser tab)"},
                {"value": "discord", "label": "Discord"},
                {"value": "webex", "label": "Webex"}
            ]
        }],
        "Icon": "phone-disconnect"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

/// Returns `(macOS virtual key code, modifier flags)` for leaving a call in `app`.
fn shortcut(app: &str, windows: bool) -> Result<(u16, u64)> {
    match (app, windows) {
        ("zoom", false) => Ok((13, CMD)),       // Cmd+W
        ("zoom", true) => Ok((12, OPTION)),     // Alt+Q
        ("teams", _) => Ok((4, CMD | SHIFT)),   // Cmd/Ctrl+Shift+H
        ("meet", _) => Ok((13, CMD)),           // Cmd/Ctrl+W
        ("discord", _) => Ok((4, CMD | SHIFT)), // Cmd/Ctrl+Shift+H
        ("webex", _) => Ok((37, CMD)),          // Cmd/Ctrl+L
        _ => bail!("app must be zoom, teams, meet, discord or webex"),
    }
}

async fn run(settings: &Value) -> Result<()> {
    let app = settings
        .get("app")
        .and_then(Value::as_str)
        .unwrap_or("zoom");
    let (code, flags) = shortcut(app, cfg!(windows))?;
    crate::computer::key(code, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_call_app_and_is_sensitive() {
        const { assert!(ACTION.sensitive) };
        assert_eq!(shortcut("zoom", false).unwrap(), (13, CMD));
        assert_eq!(shortcut("zoom", true).unwrap(), (12, OPTION));
        assert_eq!(shortcut("teams", false).unwrap(), (4, CMD | SHIFT));
        assert_eq!(shortcut("meet", true).unwrap(), (13, CMD));
        assert_eq!(shortcut("discord", true).unwrap(), (4, CMD | SHIFT));
        assert_eq!(shortcut("webex", false).unwrap(), (37, CMD));
        assert!(shortcut("skype", false).is_err());
    }
}
