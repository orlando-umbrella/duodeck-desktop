//! Moves to the desktop (Space) on the left or the right. A key for now; turning a dial needs a hook in knobs.rs.
use super::util::{CTRL, WIN, choice, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "switch-space",
    name: "Switch desktop",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"direction","type":"enum","label":"Direction","default":"right","options":[{"value":"left","label":"Left"},{"value":"right","label":"Right"}]}],"Icon":"stack"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let key = choice(settings, "direction", "right", &["left", "right"])?;
    shortcut_dir(key)
}

fn shortcut_dir(key: &str) -> Result<()> {
    tap(key, if cfg!(windows) { WIN | CTRL } else { CTRL })
}
