//! Changes the desktop wallpaper to an image file on disk.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, path::Path, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "wallpaper",
    name: "Change wallpaper",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "path",
            "type": "text",
            "label": "Image path",
            "required": true
        }],
        "Icon": "image"
    })
}

pub fn validate_path(settings: &Value) -> Result<&str> {
    let path = crate::computer::text(settings, "path")?.trim();
    if path.is_empty() {
        bail!("path must be a nonempty image path");
    }
    let p = Path::new(path);
    if !p.is_absolute() {
        bail!("wallpaper path must be an absolute file path");
    }
    Ok(path)
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let path = validate_path(settings)?;
    if !Path::new(path).is_file() {
        bail!("wallpaper image file does not exist");
    }
    #[cfg(target_os = "macos")]
    {
        // Passed as an argument to `on run argv`, never interpolated into AppleScript source.
        const SCRIPT: &str = "on run argv\ntell application \"System Events\" to set picture of every desktop to item 1 of argv\nend run";
        crate::computer::run("/usr/bin/osascript", &["-e", SCRIPT, "--", path]).await
    }
    #[cfg(windows)]
    {
        let owned = path.to_owned();
        tokio::task::spawn_blocking(move || win_set_wallpaper(&owned)).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = path;
        bail!("wallpaper requires macOS or Windows")
    }
}

#[cfg(windows)]
fn win_set_wallpaper(path: &str) -> Result<()> {
    const SPI_SETDESKWALLPAPER: u32 = 0x0014;
    const SPIF_UPDATEINIFILE: u32 = 0x01;
    const SPIF_SENDCHANGE: u32 = 0x02;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, pv: *const u16, win_ini: u32) -> i32;
    }
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    if unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            wide.as_ptr(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    } == 0
    {
        bail!("Windows refused to set the wallpaper");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_absolute_nonempty_path() {
        assert!(validate_path(&json!({})).is_err());
        assert!(validate_path(&json!({"path": ""})).is_err());
        assert!(validate_path(&json!({"path": "relative/photo.png"})).is_err());
        #[cfg(not(windows))]
        assert_eq!(
            validate_path(&json!({"path": "/tmp/wall.png"})).unwrap(),
            "/tmp/wall.png"
        );
        #[cfg(windows)]
        assert_eq!(
            validate_path(&json!({"path": r"C:\wall.png"})).unwrap(),
            r"C:\wall.png"
        );
    }
}
