//! Shared helpers for network and streaming built-ins: fixed programs and argument arrays, never a shell.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

/// Runs `program` with `args` and `env`, returning trimmed stdout.
pub async fn output(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    limit: Duration,
) -> Result<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // no console window
    let out = tokio::time::timeout(limit, command.output())
        .await
        .context("action timed out")?
        .with_context(|| format!("cannot run {program}"))?;
    if !out.status.success() {
        bail!("{program} failed: {}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Runs a fixed Windows PowerShell script; any value reaches it via `env`, never interpolated into code.
#[cfg(windows)]
pub async fn powershell(script: &str, env: &[(&str, &str)], limit: Duration) -> Result<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let program = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
    output(
        &program,
        &["-NoProfile", "-NonInteractive", "-Command", script],
        env,
        limit,
    )
    .await
}

/// Runs a fixed macOS JXA/AppleScript; values arrive via `argv`, never interpolated into code.
#[cfg(target_os = "macos")]
pub async fn osascript(
    language: &str,
    script: &str,
    args: &[&str],
    limit: Duration,
) -> Result<String> {
    let mut all = vec!["-l", language, "-e", script];
    all.extend_from_slice(args);
    output("/usr/bin/osascript", &all, &[], limit).await
}

/// Reads an enum mode setting, defaulting to `default` when absent.
pub fn parse_mode<'a>(settings: &'a Value, default: &'a str, allowed: &[&str]) -> Result<&'a str> {
    let mode = settings
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or(default);
    if allowed.contains(&mode) {
        Ok(mode)
    } else {
        bail!("mode must be one of {}", allowed.join(", "))
    }
}

/// Rejects control characters and leading flags so values are safe as CLI arguments.
pub fn safe_arg<'a>(settings: &'a Value, field: &str, max: usize) -> Result<&'a str> {
    let value = crate::computer::text(settings, field)?.trim();
    if value.is_empty()
        || value.len() > max
        || value.starts_with('-')
        || value.chars().any(|c| c.is_control())
    {
        bail!("{field} contains invalid characters");
    }
    Ok(value)
}
