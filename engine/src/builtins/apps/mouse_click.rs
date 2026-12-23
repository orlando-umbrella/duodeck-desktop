//! Clicks where the pointer is: click, double-click or right-click.
use super::util::choice;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use crate::input::{Button, Event, Submitted, submit};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "mouse-click",
    name: "Mouse click",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"click","type":"enum","label":"Click","default":"left","options":[{"value":"left","label":"Click"},{"value":"double","label":"Double-click"},{"value":"right","label":"Right-click"}]}],"Icon":"cursor-click"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let (button, count) = match choice(settings, "click", "left", &["left", "double", "right"])? {
        "double" => (Button::Left, 2),
        "right" => (Button::Right, 1),
        _ => (Button::Left, 1),
    };
    for _ in 0..count {
        for down in [true, false] {
            if matches!(
                submit(Event::Button { button, down }),
                Submitted::AccessibilityRequired
            ) {
                bail!("macOS Accessibility permission required");
            }
        }
    }
    Ok(())
}
