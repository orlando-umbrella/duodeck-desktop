//! Windows only: keeps the active window above the others, and lets it go again (no public Mac API floats another app).
use crate::builtins::{Builtin, KEY};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "pin-window",
    name: "Pin window on top",
    os: &["windows"],
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"push-pin"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    pin()
}

#[cfg(windows)]
fn pin() -> Result<()> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowLongW(window: *mut c_void, index: i32) -> i32;
        fn SetWindowPos(
            window: *mut c_void,
            after: isize,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            flags: u32,
        ) -> i32;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOPMOST: i32 = 0x8;
    // HWND_TOPMOST and HWND_NOTOPMOST; keep position, size and focus.
    const TOPMOST: isize = -1;
    const NOT_TOPMOST: isize = -2;
    const SWP_NOSIZE_NOMOVE_NOACTIVATE: u32 = 0x1 | 0x2 | 0x10;
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() {
            bail!("no active window");
        }
        let pinned = GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TOPMOST != 0;
        let after = if pinned { NOT_TOPMOST } else { TOPMOST };
        if SetWindowPos(window, after, 0, 0, 0, 0, SWP_NOSIZE_NOMOVE_NOACTIVATE) == 0 {
            bail!("could not change the window (an elevated program cannot be pinned)");
        }
    }
    Ok(())
}
#[cfg(not(windows))]
fn pin() -> Result<()> {
    bail!("pinning a window on top needs Windows")
}
