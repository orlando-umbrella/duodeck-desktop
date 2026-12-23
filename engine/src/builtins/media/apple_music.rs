//! Plays one of the user's Apple Music playlists, by name, through the Music app's scripting interface.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "music-playlist",
    name: "Play Apple Music playlist",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"playlist","type":"text","label":"Playlist name","required":true}],"Icon":"music-notes"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let name = crate::computer::text(settings, "playlist")?;
    if name.chars().count() > 200 {
        bail!("playlist must be at most 200 characters");
    }
    #[cfg(target_os = "macos")]
    {
        // The name is the script's argv, never part of its text.
        const SCRIPT: &str =
            "on run argv\ntell application \"Music\" to play playlist (item 1 of argv)\nend run";
        super::exec::osascript(
            "AppleScript",
            SCRIPT,
            &[name],
            std::time::Duration::from_secs(30),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        bail!("the Music app needs macOS")
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn a_playlist_name_is_required_and_bounded() {
        for bad in [
            serde_json::json!({}),
            serde_json::json!({"playlist":""}),
            serde_json::json!({"playlist":"x".repeat(201)}),
        ] {
            assert!(super::run(&bad).await.is_err());
        }
    }
}
