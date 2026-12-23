//! Starts and stops a screen recording. macOS: the first press records (up to an hour) into the Pictures folder, the next
//! one stops it; it asks once for Screen Recording permission. Windows: the key presses Win+Alt+R, the Xbox Game Bar's
//! record toggle, so the Game Bar must be on (it is by default) and the clip lands in Videos\Captures.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "screen-recording",
    name: "Screen recording",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"video-camera"})
}

fn press(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

#[cfg(target_os = "macos")]
static RECORDING: std::sync::Mutex<Option<tokio::process::Child>> = std::sync::Mutex::new(None);

async fn run() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use anyhow::Context;
        use std::time::Duration;
        let running = {
            let mut slot = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
            // A recording that ended by itself (the hour is up, or it was stopped from the menu bar) is not "running".
            if slot
                .as_mut()
                .is_some_and(|child| child.try_wait().is_ok_and(|done| done.is_some()))
            {
                *slot = None;
            }
            slot.take()
        };
        if let Some(mut child) = running {
            // screencapture finishes the movie file when it gets an interrupt.
            let pid = child
                .id()
                .context("the recording already ended")?
                .to_string();
            super::exec::output("/bin/kill", &["-INT", &pid], &[], Duration::from_secs(5)).await?;
            tokio::time::timeout(Duration::from_secs(15), child.wait())
                .await
                .context("the recording did not finish")??;
            return Ok(());
        }
        let file = super::screenshot::capture_path(
            &super::screenshot::pictures()?,
            super::screenshot::stamp(),
            "mov",
        );
        let child = tokio::process::Command::new("/usr/sbin/screencapture")
            .args(["-x", "-v", "-V", "3600", file.as_str()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("cannot run screencapture")?;
        *RECORDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        Ok(())
    }
    #[cfg(windows)]
    {
        // Windows key (1 << 40) + Alt (1 << 19) + R (macOS code 15)
        crate::computer::key(15, (1 << 40) | (1 << 19))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        anyhow::bail!("screen recording needs macOS or Windows")
    }
}
