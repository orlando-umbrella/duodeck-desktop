//! Scrolls the window under the pointer. A key for now; a dial needs a hook in knobs.rs.
use super::util::choice;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use crate::input::{Event, Submitted, submit};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "scroll",
    name: "Scroll",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"direction","type":"enum","label":"Direction","default":"down","options":[{"value":"up","label":"Up"},{"value":"down","label":"Down"},{"value":"left","label":"Left"},{"value":"right","label":"Right"}]},{"key":"distance","type":"enum","label":"Distance","default":"page","options":[{"value":"line","label":"A few lines"},{"value":"page","label":"Half a page"},{"value":"far","label":"A page or more"}]}],"Icon":"mouse"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let pixels = match choice(settings, "distance", "page", &["line", "page", "far"])? {
        "line" => 60.0,
        "page" => 300.0,
        _ => 900.0,
    };
    // A finger moving up scrolls the page down: the pointer protocol counts the wheel, so down is negative.
    let (dx, dy) = match choice(
        settings,
        "direction",
        "down",
        &["up", "down", "left", "right"],
    )? {
        "up" => (0.0, pixels),
        "down" => (0.0, -pixels),
        "left" => (pixels, 0.0),
        _ => (-pixels, 0.0),
    };
    match submit(Event::Scroll { dx, dy }) {
        Submitted::Queued => Ok(()),
        Submitted::AccessibilityRequired => bail!("macOS Accessibility permission required"),
    }
}
