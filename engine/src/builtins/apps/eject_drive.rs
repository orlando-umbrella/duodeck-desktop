//! Unmounts and ejects an external drive: by its name in /Volumes on a Mac, by its letter (E:) on Windows.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "eject-drive",
    name: "Eject drive",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"volume","type":"text","label":"Drive name (Mac) or letter (Windows)","required":true}],"Icon":"hard-drive"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let volume = crate::computer::text(settings, "volume")?;
    eject(volume).await
}

/// A volume name is one folder name under /Volumes: no path, no flag.
#[cfg(any(not(windows), test))]
fn valid_volume(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name.contains(['/', '\0'])
        && name != ".."
}
/// A drive letter and a colon.
#[cfg(any(windows, test))]
fn valid_letter(name: &str) -> bool {
    matches!(name.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

#[cfg(windows)]
async fn eject(drive: &str) -> Result<()> {
    if !valid_letter(drive) {
        bail!("drive must be a letter and a colon, like E:");
    }
    // The Explorer "Eject" verb, the one the taskbar uses; the letter was checked above.
    let script = format!(
        "(New-Object -comObject Shell.Application).Namespace(17).ParseName('{drive}').InvokeVerb('Eject')"
    );
    let shell = super::util::system32(r"WindowsPowerShell\v1.0\powershell.exe");
    super::util::output(
        &shell,
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        None,
        std::time::Duration::from_secs(30),
    )
    .await?;
    Ok(())
}
#[cfg(not(windows))]
async fn eject(volume: &str) -> Result<()> {
    if !valid_volume(volume) {
        bail!("volume must be a name from /Volumes");
    }
    crate::computer::run(
        "/usr/sbin/diskutil",
        &["eject", &format!("/Volumes/{volume}")],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_volume_name_or_a_drive_letter_is_accepted() {
        assert!(
            valid_volume("Backup SSD")
                && !valid_volume("../etc")
                && !valid_volume("a/b")
                && !valid_volume("-f")
        );
        assert!(
            valid_letter("E:")
                && valid_letter("c:")
                && !valid_letter("E:\\")
                && !valid_letter("1:")
                && !valid_letter("E")
        );
    }
}
