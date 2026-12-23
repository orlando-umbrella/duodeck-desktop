//! Quits the frontmost app (Command+Q on a Mac, Alt+F4 closes its window on Windows).
use super::util::{ALT, CMD, shortcut};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "quit-app",
    name: "Quit app",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: true,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"power"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    shortcut(("q", CMD), ("f4", ALT))
}
