//! Mutes and unmutes the default microphone. macOS has no mute switch for input, so mute is input volume 0 and unmute
//! brings back the level it had; Windows flips the capture endpoint's mute.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "mic-mute",
    name: "Microphone mute",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"microphone-slash"})
}

fn press(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run())
}

/// The input volume to set now: 0 when the microphone is live, the level it had before when it is muted.
/// `before` keeps the live level between presses (a Mac that starts muted gets 75).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn toggled(current: i64, before: &std::sync::atomic::AtomicI64) -> i64 {
    use std::sync::atomic::Ordering::Relaxed;
    if current == 0 {
        before.load(Relaxed)
    } else {
        before.store(current, Relaxed);
        0
    }
}

async fn run() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::{sync::atomic::AtomicI64, time::Duration};
        static BEFORE: AtomicI64 = AtomicI64::new(75);
        let limit = Duration::from_secs(10);
        let read = "input volume of (get volume settings)";
        let current: i64 = super::exec::osascript("AppleScript", read, &[], limit)
            .await?
            .parse()
            .unwrap_or(0);
        let next = toggled(current, &BEFORE);
        super::exec::osascript(
            "AppleScript",
            &format!("set volume input volume {next}"),
            &[],
            limit,
        )
        .await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(crate::knobs::toggle_mic_mute).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        anyhow::bail!("computer actions require macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::toggled;
    use std::sync::atomic::AtomicI64;

    #[test]
    fn mute_remembers_the_level_and_unmute_restores_it() {
        let before = AtomicI64::new(75);
        assert_eq!(toggled(40, &before), 0);
        assert_eq!(toggled(0, &before), 40);
        // a Mac that was muted before DuoDeck ran gets the default level
        assert_eq!(toggled(0, &AtomicI64::new(75)), 75);
    }
}
