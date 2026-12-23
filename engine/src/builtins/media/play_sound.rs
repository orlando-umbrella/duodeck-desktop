//! Plays a sound file that is on the computer: `afplay` on macOS, the .NET `SoundPlayer` (WAV) on Windows.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, path::Path, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "play-sound",
    name: "Play sound file",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"path","type":"text","label":"Sound file (full path)","required":true}],"Icon":"speaker-high"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

/// What each system can play without more software. shortcut: Windows plays WAV only, until a player is worth bundling.
fn playable(path: &Path, windows: bool) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if windows {
        ext == "wav"
    } else {
        matches!(ext.as_str(), "wav" | "mp3" | "m4a" | "aif" | "aiff" | "caf")
    }
}

async fn run(settings: &Value) -> Result<()> {
    let text = crate::computer::text(settings, "path")?;
    let path = Path::new(text);
    if !path.is_absolute() || !path.is_file() {
        bail!("path must be the full path of a file on this computer");
    }
    if !playable(path, cfg!(windows)) {
        bail!(
            "this computer plays {} files",
            if cfg!(windows) {
                "WAV"
            } else {
                "WAV, MP3, M4A, AIFF and CAF"
            }
        );
    }
    let limit = std::time::Duration::from_secs(600);
    #[cfg(target_os = "macos")]
    {
        super::exec::output("/usr/bin/afplay", &[text], &[], limit).await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        const SCRIPT: &str = "(New-Object System.Media.SoundPlayer $env:DUODECK_FILE).PlaySync()";
        super::exec::powershell(SCRIPT, &[("DUODECK_FILE", text)], limit).await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = limit;
        bail!("computer actions require macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::playable;
    use std::path::Path;

    #[test]
    fn each_system_names_what_it_plays() {
        assert!(playable(Path::new("/a/b.MP3"), false));
        assert!(playable(Path::new("/a/b.wav"), true));
        assert!(!playable(Path::new("/a/b.mp3"), true));
        assert!(!playable(Path::new("/a/b"), false));
    }

    #[tokio::test]
    async fn only_real_absolute_files_play() {
        for path in ["relative.wav", "/no/such/file.wav", "", "-v"] {
            assert!(
                super::run(&serde_json::json!({ "path": path }))
                    .await
                    .is_err()
            );
        }
    }
}
