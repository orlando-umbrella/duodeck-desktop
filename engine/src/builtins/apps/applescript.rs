//! Runs an AppleScript or JavaScript for Automation script. Local only and a phone asks first.
use super::util::choice;
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "applescript",
    name: "Run AppleScript",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"language","type":"enum","label":"Language","default":"AppleScript","options":[{"value":"AppleScript","label":"AppleScript"},{"value":"JavaScript","label":"JavaScript (JXA)"}]},{"key":"script","type":"text","label":"Script","required":true}],"Icon":"code"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let script = crate::computer::text(settings, "script")?;
    let language = choice(
        settings,
        "language",
        "AppleScript",
        &["AppleScript", "JavaScript"],
    )?;
    super::util::output(
        "/usr/bin/osascript",
        &["-l", language, "-e", script],
        None,
        Duration::from_secs(60),
    )
    .await?;
    Ok(())
}
