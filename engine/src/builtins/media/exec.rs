//! What the media built-ins share: fixed programs and argument arrays, never a shell. Anything a phone typed goes in as one
//! argument or one environment variable, never into a script's text.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
use anyhow::{Context, Result, bail};
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

/// Runs `program` and returns what it printed. `limit` is how long it may take.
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

/// A fixed Windows PowerShell script. Values reach it only through `env` (read as `$env:NAME`).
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

/// A fixed PowerShell script left running (a recording waiting for its stop file).
#[cfg(windows)]
pub fn spawn_powershell(script: &str, env: &[(&str, &str)]) -> Result<tokio::process::Child> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut command = Command::new(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000);
    command.spawn().context("cannot run PowerShell")
}

/// A macOS script run with `osascript`; `args` arrive as the script's `argv`.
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

/// Puts text on the clipboard.
pub async fn copy(text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || crate::input::set_clipboard(&text)).await?
    }
    #[cfg(not(windows))]
    {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("cannot run pbcopy")?;
        let mut stdin = child.stdin.take().context("no clipboard pipe")?;
        stdin.write_all(text.as_bytes()).await?;
        drop(stdin);
        if !child.wait().await?.success() {
            bail!("clipboard write failed");
        }
        Ok(())
    }
}

/// A whole number setting inside `min..=max`, or `default` when the setting is absent.
pub fn int(
    settings: &serde_json::Value,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64> {
    match settings.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(v) => v
            .as_i64()
            .filter(|n| (min..=max).contains(n))
            .with_context(|| format!("{key} must be a whole number from {min} to {max}")),
    }
}
