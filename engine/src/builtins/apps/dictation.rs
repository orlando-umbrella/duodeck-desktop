//! Starts dictation on this computer (Win+H on Windows, the Edit menu on a Mac).
use super::util::{WIN, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "dictation",
    name: "Dictation",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"microphone"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    if cfg!(windows) {
        return tap("h", WIN);
    }
    // The Edit menu of the frontmost app; needs Dictation switched on in System Settings.
    let script = r#"tell application "System Events" to click menu item "Start Dictation…" of menu "Edit" of menu bar 1 of (first process whose frontmost is true)"#;
    crate::computer::run("/usr/bin/osascript", &["-e", script]).await
}
