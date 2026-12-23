//! Empties the Trash or the Recycle Bin. It cannot be undone: a phone asks first.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "empty-trash",
    name: "Empty Trash",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"trash"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    empty().await
}

#[cfg(windows)]
async fn empty() -> Result<()> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHEmptyRecycleBinW(window: *mut std::ffi::c_void, root: *const u16, flags: u32) -> i32;
    }
    // No confirmation, no progress window, no sound.
    const QUIET: u32 = 0x1 | 0x2 | 0x4;
    // S_OK, or E_UNEXPECTED, which is what an empty bin answers.
    let hr = tokio::task::spawn_blocking(|| unsafe {
        SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), QUIET)
    })
    .await?;
    if hr != 0 && hr as u32 != 0x8000_FFFF {
        anyhow::bail!("could not empty the Recycle Bin ({hr:#x})");
    }
    Ok(())
}
#[cfg(not(windows))]
async fn empty() -> Result<()> {
    crate::computer::run(
        "/usr/bin/osascript",
        &["-e", "tell application \"Finder\" to empty the trash"],
    )
    .await
}
