//! Types text key by key, for fields that block paste (terminals, remote desktops).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use crate::input::{Event, Submitted};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "type-text",
    name: "Type text",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"text","type":"text","label":"Text","required":true}],"Icon":"keyboard"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let text = crate::computer::text(settings, "text")?;
    if text.chars().count() > MAX_CHARS {
        bail!("at most {MAX_CHARS} characters");
    }
    match crate::input::submit(Event::Text(text.to_owned())) {
        Submitted::Queued => Ok(()),
        Submitted::AccessibilityRequired => bail!("macOS Accessibility permission required"),
    }
}

const MAX_CHARS: usize = 2000;
