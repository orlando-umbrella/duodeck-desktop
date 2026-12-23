//! Takes a screenshot of the computer: the whole screen or, on macOS, an area picked on it. It goes to Pictures or the
//! clipboard. macOS asks once for Screen Recording permission.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "screenshot",
    name: "Screenshot",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"area","type":"enum","label":"Area","default":"full","options":[
            {"value":"full","label":"Whole screen"},{"value":"select","label":"Pick an area (Mac)"}]},
        {"key":"to","type":"enum","label":"Put it in","default":"file","options":[
            {"value":"file","label":"Pictures folder"},{"value":"clipboard","label":"Clipboard"}]}
    ],"Icon":"camera"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

/// `DuoDeck-<stamp>.<ext>` in `dir`: the one place a capture file is named (screen recording uses it too).
pub fn capture_path(dir: &str, stamp: u64, ext: &str) -> String {
    let sep = if dir.contains('\\') { '\\' } else { '/' };
    format!("{}{sep}DuoDeck-{stamp}.{ext}", dir.trim_end_matches(sep))
}

pub fn stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The Pictures folder of whoever runs the engine.
pub fn pictures() -> Result<String> {
    folder("Pictures")
}

/// A folder of the home directory (`Pictures`, `Music`).
pub fn folder(name: &str) -> Result<String> {
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok()
        .filter(|h| !h.is_empty());
    let sep = if cfg!(windows) { '\\' } else { '/' };
    match home {
        Some(h) => Ok(format!("{}{sep}{name}", h.trim_end_matches(sep))),
        None => bail!("cannot find the {name} folder"),
    }
}

fn choice<'a>(
    settings: &'a Value,
    key: &str,
    allowed: &[&str],
    default: &'a str,
) -> Result<&'a str> {
    match settings.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(v) => v
            .as_str()
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| anyhow::anyhow!("{key} must be one of {}", allowed.join(", "))),
    }
}

async fn run(settings: &Value) -> Result<()> {
    let area = choice(settings, "area", &["full", "select"], "full")?;
    let to = choice(settings, "to", &["file", "clipboard"], "file")?;
    #[cfg(target_os = "macos")]
    {
        let file = capture_path(&pictures()?, stamp(), "png");
        let mut args = vec!["-x"];
        if area == "select" {
            args.push("-i");
        }
        args.push(if to == "clipboard" {
            "-c"
        } else {
            file.as_str()
        });
        super::exec::output(
            "/usr/sbin/screencapture",
            &args,
            &[],
            std::time::Duration::from_secs(120),
        )
        .await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
$bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
if ($env:DUODECK_TO -eq 'clipboard') { [System.Windows.Forms.Clipboard]::SetImage($bmp) }
else { New-Item -ItemType Directory -Force -Path (Split-Path $env:DUODECK_FILE) | Out-Null; $bmp.Save($env:DUODECK_FILE, [System.Drawing.Imaging.ImageFormat]::Png) }
"#;
        if area == "select" {
            bail!("picking an area works on a Mac; choose the whole screen");
        }
        let file = capture_path(&pictures()?, stamp(), "png");
        super::exec::powershell(
            SCRIPT,
            &[("DUODECK_TO", to), ("DUODECK_FILE", file.as_str())],
            std::time::Duration::from_secs(30),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (area, to);
        bail!("computer actions require macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn capture_files_are_named_once_for_both_systems() {
        assert_eq!(
            super::capture_path("/Users/a/Pictures/", 7, "png"),
            "/Users/a/Pictures/DuoDeck-7.png"
        );
        assert_eq!(
            super::capture_path(r"C:\Users\a\Pictures", 7, "png"),
            r"C:\Users\a\Pictures\DuoDeck-7.png"
        );
    }

    #[test]
    fn only_known_areas_and_places_are_taken() {
        assert_eq!(
            super::choice(&json!({}), "area", &["full", "select"], "full").unwrap(),
            "full"
        );
        assert!(
            super::choice(&json!({"area":"../x"}), "area", &["full", "select"], "full").is_err()
        );
        assert!(super::choice(&json!({"area":5}), "area", &["full"], "full").is_err());
    }
}
