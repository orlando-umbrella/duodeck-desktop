//! Toggles the system screen reader: VoiceOver (Cmd+F5) on macOS, Narrator (Win+Ctrl+Enter) on Windows.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "screen-reader",
    name: "Screen reader",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "waveform"})
}

fn press(_settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

async fn run() -> Result<()> {
    if cfg!(windows) {
        // Win + Ctrl + Enter
        crate::computer::send_key(36, (1 << 40) | (1 << 18))
    } else {
        // Cmd + F5
        crate::computer::send_key(96, 1 << 20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_reader_requires_accessibility_and_runs_on_both_os() {
        const { assert!(ACTION.accessibility) };
        assert_eq!(ACTION.os, MAC_WINDOWS);
    }
}
