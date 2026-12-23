//! Runs a command in zsh on this Mac. Local only (never in a shared profile) and a phone asks first.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "shell-script",
    name: "Run shell script",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"command","type":"text","label":"Command","required":true}],"Icon":"terminal-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let command = crate::computer::text(settings, "command")?;
    super::util::output("/bin/zsh", &["-c", command], None, Duration::from_secs(60)).await?;
    Ok(())
}
