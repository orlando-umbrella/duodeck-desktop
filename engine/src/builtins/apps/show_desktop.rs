//! Shows the desktop (F11 on a Mac, Win+D on Windows).
use super::util::{WIN, shortcut};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "show-desktop",
    name: "Show desktop",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"desktop"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    shortcut(("f11", 0), ("d", WIN))
}
