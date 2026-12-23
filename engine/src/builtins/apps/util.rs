//! What the apps, window and input built-ins share: modifier bits, a key by name, and fixed programs. Never a shell.
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::process::Command;

pub const SHIFT: u64 = 1 << 17;
pub const CTRL: u64 = 1 << 18;
pub const ALT: u64 = 1 << 19;
pub const CMD: u64 = 1 << 20;
pub const FN: u64 = 1 << 23;
/// The Windows key: the engine's own bit, macOS never sees it.
pub const WIN: u64 = 1 << 40;

/// One shortcut by key name and modifier bits.
pub fn tap(name: &str, flags: u64) -> Result<()> {
    let code = crate::input::keycode(name).with_context(|| format!("unknown key {name}"))?;
    crate::computer::send_key(code, flags)
}

/// The shortcut for this system: `mac` and `win` are `(key, modifiers)`.
pub fn shortcut(mac: (&str, u64), win: (&str, u64)) -> Result<()> {
    let (name, flags) = if cfg!(windows) { win } else { mac };
    tap(name, flags)
}

/// A setting that must be one of `allowed` (or `default` when missing).
pub fn choice<'a>(
    settings: &'a Value,
    key: &str,
    default: &'a str,
    allowed: &[&str],
) -> Result<&'a str> {
    let value = settings[key].as_str().unwrap_or(default);
    if !allowed.contains(&value) {
        bail!("{key} must be one of {}", allowed.join(", "));
    }
    Ok(value)
}

/// A path or name typed into a key: nonempty, no NUL, and a leading `~/` is this user's home.
pub fn path(settings: &Value, key: &str) -> Result<String> {
    let value = crate::computer::text(settings, key)?;
    match (value.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => Ok(format!("{home}/{rest}")),
        _ => Ok(value.to_owned()),
    }
}

/// Runs a fixed program with a time limit and returns what it printed. A nonzero exit is an error.
pub async fn output(
    program: &str,
    args: &[&str],
    dir: Option<&Path>,
    limit: Duration,
) -> Result<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let out = tokio::time::timeout(limit, command.output())
        .await
        .context("action timed out")?
        .with_context(|| format!("cannot run {program}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{program} failed: {}",
            why.trim().lines().next().unwrap_or("no message")
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Starts a fixed program and ignores its exit status (explorer exits 1 when it worked).
#[cfg(windows)]
pub async fn launch(program: &str, args: &[&str]) -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(30),
        Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .status(),
    )
    .await
    .context("action timed out")?
    .with_context(|| format!("cannot run {program}"))?;
    Ok(())
}

/// `%SystemRoot%\System32\<file>`.
#[cfg(windows)]
pub fn system32(file: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32\{file}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_choice_must_be_listed() {
        assert_eq!(choice(&json!({}), "m", "a", &["a", "b"]).unwrap(), "a");
        assert_eq!(
            choice(&json!({"m": "b"}), "m", "a", &["a", "b"]).unwrap(),
            "b"
        );
        assert!(choice(&json!({"m": "c"}), "m", "a", &["a", "b"]).is_err());
    }

    #[test]
    fn tilde_is_home_and_empty_is_refused() {
        assert!(path(&json!({"p": ""}), "p").is_err());
        assert_eq!(path(&json!({"p": "/tmp/x"}), "p").unwrap(), "/tmp/x");
        if let Ok(home) = std::env::var("HOME") {
            assert_eq!(
                path(&json!({"p": "~/a"}), "p").unwrap(),
                format!("{home}/a")
            );
        }
    }
}
