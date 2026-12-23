//! Turns Stage Manager on or off on a Mac; opens the Snap layouts on Windows (Win+Z).
use super::util::{WIN, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "stage-manager",
    name: "Stage Manager or Snap layouts",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"app-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    if cfg!(windows) {
        return tap("z", WIN);
    }
    const DOMAIN: &str = "com.apple.WindowManager";
    let on = super::util::output(
        "/usr/bin/defaults",
        &["read", DOMAIN, "GloballyEnabled"],
        None,
        Duration::from_secs(10),
    )
    .await
    .map(|v| v.trim() == "1")
    .unwrap_or(false);
    let next = if on { "false" } else { "true" };
    crate::computer::run(
        "/usr/bin/defaults",
        &["write", DOMAIN, "GloballyEnabled", "-bool", next],
    )
    .await
}
