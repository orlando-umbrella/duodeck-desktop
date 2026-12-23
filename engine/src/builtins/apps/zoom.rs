//! Zoom in, out or back to actual size in a browser, editor or canvas (Command or Control with + - 0).
use super::util::{CMD, choice, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "zoom",
    name: "Zoom",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"direction","type":"enum","label":"Direction","default":"in","options":[{"value":"in","label":"Zoom in"},{"value":"out","label":"Zoom out"},{"value":"reset","label":"Actual size"}]}],"Icon":"magnifying-glass-plus"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    // Command is the shortcut key on both systems (Control on Windows).
    let key = match choice(settings, "direction", "in", &["in", "out", "reset"])? {
        "in" => "=",
        "out" => "-",
        _ => "0",
    };
    tap(key, CMD)
}
