//! Moves the active window to the next screen, keeping its place on it.
use super::util::{SHIFT, WIN, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "next-monitor",
    name: "Move window to next screen",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"monitor"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    if cfg!(windows) {
        return tap("right", WIN | SHIFT);
    }
    crate::computer::run(
        "/usr/bin/osascript",
        &["-l", "JavaScript", "-e", MOVE_WINDOW],
    )
    .await
}

/// JXA: finds the screen holding the middle of the frontmost window and moves the window to the same spot on the next one.
/// System Events and AppKit disagree on where the origin is (top left against bottom left): AppKit frames are flipped.
const MOVE_WINDOW: &str = r#"
ObjC.import('AppKit');
const screens = $.NSScreen.screens;
const n = screens.count;
const top = $.NSScreen.screens.objectAtIndex(0).frame.size.height;
const frames = [];
for (let i = 0; i < n; i++) {
  const f = screens.objectAtIndex(i).frame;
  frames.push({x: f.origin.x, y: top - f.origin.y - f.size.height, w: f.size.width, h: f.size.height});
}
const proc = Application('System Events').processes.whose({frontmost: true})[0];
const win = proc.windows[0];
const [x, y] = win.position();
const [w, h] = win.size();
const cx = x + w / 2, cy = y + h / 2;
let at = frames.findIndex(f => cx >= f.x && cx < f.x + f.w && cy >= f.y && cy < f.y + f.h);
if (at < 0) at = 0;
const from = frames[at], to = frames[(at + 1) % n];
const nx = Math.min(Math.max(to.x + (x - from.x), to.x), to.x + to.w - w);
const ny = Math.min(Math.max(to.y + (y - from.y), to.y), to.y + to.h - h);
win.position = [nx, ny];
"#;
