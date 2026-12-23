//! Opens a file or folder with its default app. Programs and scripts are refused: a deck from someone else must not run them.
use super::util::path;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "open-file",
    name: "Open file or folder",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"path","type":"text","label":"File or folder","required":true}],"Icon":"folder-open"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let path = path(settings, "path")?;
    refuse_programs(&path)?;
    open_path(&path).await
}

/// Extensions that start a program or run a script when opened.
const PROGRAMS: &[&str] = &[
    "app", "command", "tool", "workflow", "scpt", "sh", "zsh", "exe", "bat", "cmd", "com", "ps1",
    "msi", "scr", "vbs", "js", "wsf", "lnk", "cpl", "reg", "jar", "pkg", "dmg",
];

/// A path that would start a program is refused; a folder or document is fine.
pub(super) fn refuse_programs(path: &str) -> Result<()> {
    let extension = std::path::Path::new(path.trim_end_matches(['/', '\\']))
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if PROGRAMS.contains(&extension.as_str()) {
        bail!("Open app starts programs; Open file opens documents and folders");
    }
    Ok(())
}

#[cfg(windows)]
async fn open_path(path: &str) -> Result<()> {
    super::util::launch(
        &super::util::system32("rundll32.exe"),
        &["url.dll,FileProtocolHandler", path],
    )
    .await
}
#[cfg(not(windows))]
async fn open_path(path: &str) -> Result<()> {
    crate::computer::run("/usr/bin/open", &["--", path]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_and_scripts_do_not_open() {
        for bad in [
            "/Applications/Safari.app",
            "~/x.command",
            "C:\\Temp\\a.EXE",
            "run.ps1",
            "/Applications/Safari.app/",
        ] {
            assert!(refuse_programs(bad).is_err(), "{bad}");
        }
        for good in [
            "/Users/me/Downloads",
            "notes.md",
            "C:\\Users\\me\\report.pdf",
            "noextension",
        ] {
            assert!(refuse_programs(good).is_ok(), "{good}");
        }
    }
}
