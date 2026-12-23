//! Runs an Apple Shortcut by name (`/usr/bin/shortcuts`, macOS only).
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "shortcut",
    name: "Run Apple Shortcut",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"name","type":"text","label":"Shortcut name","required":true}],"Icon":"lightning"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let name = crate::computer::text(settings, "name")?;
    crate::computer::run("/usr/bin/shortcuts", &["run", "--", name]).await
}
