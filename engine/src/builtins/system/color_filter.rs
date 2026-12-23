//! Toggles Invert Colors on macOS (Ctrl+Opt+Cmd+8) or Color Filters on Windows (Win+Ctrl+C).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "color-filter",
    name: "Color filter",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "eye"})
}

fn press(_settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

async fn run() -> Result<()> {
    if cfg!(windows) {
        // Win + Ctrl + C
        crate::computer::send_key(8, (1 << 40) | (1 << 18))
    } else {
        // Ctrl + Opt + Cmd + 8
        crate::computer::send_key(28, (1 << 20) | (1 << 19) | (1 << 18))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_filter_runs_on_mac_and_windows() {
        assert_eq!(ACTION.os, MAC_WINDOWS);
        const { assert!(ACTION.accessibility) };
    }
}
