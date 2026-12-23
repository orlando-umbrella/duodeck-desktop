//! Snaps the active window: left, right, top, bottom, fill or center (macOS 15 tiling; Windows has left, right and fill).
use super::util::{CTRL, FN, WIN, choice, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "tile-window",
    name: "Tile window",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"place","type":"enum","label":"Place","default":"left","options":[{"value":"left","label":"Left half"},{"value":"right","label":"Right half"},{"value":"top","label":"Top half"},{"value":"bottom","label":"Bottom half"},{"value":"max","label":"Fill the screen"},{"value":"center","label":"Center"}]}],"Icon":"app-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let place = choice(
        settings,
        "place",
        "left",
        &["left", "right", "top", "bottom", "max", "center"],
    )?;
    if cfg!(windows) {
        return match place {
            "left" | "right" | "max" => tap(if place == "max" { "up" } else { place }, WIN),
            _ => bail!("Windows snaps a window to the left, right or the whole screen"),
        };
    }
    // macOS 15 window tiling: fn+Control and an arrow, F (fill) or C (center).
    let key = match place {
        "max" => "f",
        "center" => "c",
        "top" => "up",
        "bottom" => "down",
        other => other,
    };
    tap(key, FN | CTRL)
}
