//! Empties this computer's clipboard, for after a password.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "clear-clipboard",
    name: "Clear clipboard",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"clipboard"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    clear().await
}

#[cfg(windows)]
async fn clear() -> Result<()> {
    tokio::task::spawn_blocking(crate::input::clear_clipboard).await?
}
#[cfg(not(windows))]
async fn clear() -> Result<()> {
    // An empty text replaces whatever was there.
    crate::computer::copy_text("").await
}
