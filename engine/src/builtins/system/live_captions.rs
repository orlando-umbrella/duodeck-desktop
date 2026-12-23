//! Toggles Windows 11 Live Captions (Win+Ctrl+L).
use crate::builtins::{Builtin, KEY};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "live-captions",
    name: "Live captions",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "closed-captioning"})
}

fn press(_settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

async fn run() -> Result<()> {
    if !cfg!(windows) {
        bail!("Live Captions shortcut requires Windows");
    }
    // Win + Ctrl + L
    crate::computer::send_key(37, (1 << 40) | (1 << 18))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_captions_is_windows_only() {
        assert_eq!(ACTION.os, WINDOWS);
    }
}
