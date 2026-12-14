//! Installed applications for the "Open app" picker: name, bundle id, path and a small icon.
//!
//! macOS only. One `osascript` (JXA) process walks /Applications, ~/Applications and
//! /System/Applications (one folder level down, so Utilities is included) and asks NSWorkspace for each
//! icon, drawn at exactly 64 x 64 px (whatever the display's scale), so the reply stays small. The result is cached in memory and in
//! `apps.json` in the data dir, so the picker opens instantly; `refresh: true` rescans.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::process::Command;

/// Defines `run(argv)`; `osascript -e <script> <roots...>` calls it with the roots.
const SCRIPT: &str = include_str!("apps.jxa.js");
/// A cached list older than this is returned immediately and rescanned in the background.
const STALE_AFTER: Duration = Duration::from_secs(600);
const SCAN_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Cache {
    apps: Value,
    scanned_at: u64,
    fresh: Option<Instant>,
}
static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
static SCANNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static DISK: OnceLock<PathBuf> = OnceLock::new();

fn cache() -> &'static Mutex<Option<Cache>> {
    CACHE.get_or_init(|| Mutex::new(None))
}
/// Where `apps.json` lives. Called once at startup with the engine data dir.
pub fn init(data_dir: &Path) {
    let path = data_dir.join("apps.json");
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        && value["apps"].is_array()
    {
        *cache().lock().unwrap() = Some(Cache {
            apps: value["apps"].clone(),
            scanned_at: value["scannedAt"].as_u64().unwrap_or(0),
            fresh: None,
        });
    }
    let _ = DISK.set(path);
}
fn roots() -> Vec<String> {
    let mut roots = vec!["/Applications".to_owned()];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(format!("{}/Applications", home.to_string_lossy()));
    }
    roots.push("/System/Applications".to_owned());
    roots
}

/// The `engine.apps` result. Waits for a scan only when nothing is cached yet (or `refresh`).
pub async fn list(refresh: bool) -> Result<Value> {
    if !cfg!(target_os = "macos") {
        return Ok(json!({"apps":[],"scannedAt":0}));
    }
    let cached = cache().lock().unwrap().clone();
    match cached {
        Some(c) if !refresh => {
            if c.fresh.is_none_or(|at| at.elapsed() > STALE_AFTER) {
                tokio::spawn(async {
                    let _ = rescan().await;
                });
            }
            Ok(json!({"apps":c.apps,"scannedAt":c.scanned_at}))
        }
        _ => rescan().await,
    }
}
async fn rescan() -> Result<Value> {
    // Concurrent callers share one scan: the second waits, then reads the fresh cache.
    let started = Instant::now();
    let _guard = SCANNING.lock().await;
    if let Some(c) = cache().lock().unwrap().clone()
        && c.fresh.is_some_and(|at| at > started)
    {
        return Ok(json!({"apps":c.apps,"scannedAt":c.scanned_at}));
    }
    let apps = scan().await?;
    let scanned_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Some(path) = DISK.get() {
        let _ = crate::security::private_write(
            path,
            &serde_json::to_vec(&json!({"scannedAt":scanned_at,"apps":apps}))?,
        );
    }
    *cache().lock().unwrap() = Some(Cache {
        apps: apps.clone(),
        scanned_at,
        fresh: Some(Instant::now()),
    });
    Ok(json!({"apps":apps,"scannedAt":scanned_at}))
}
async fn scan() -> Result<Value> {
    let mut command = Command::new("/usr/bin/osascript");
    command
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .args(roots())
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(SCAN_TIMEOUT, command.output())
        .await
        .context("app scan timed out")??;
    if !output.status.success() {
        bail!(
            "app scan failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    // osascript prints the returned JSON string followed by a newline.
    let apps: Value = serde_json::from_slice(output.stdout.trim_ascii())?;
    Ok(apps)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn script_defines_run() {
        assert!(SCRIPT.contains("function run(argv)"));
    }
    #[tokio::test]
    async fn cached_list_is_served_without_a_scan() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("apps.json"),
            json!({"scannedAt":7,"apps":[{"name":"Calculator","bundleId":"com.apple.calculator","path":"/System/Applications/Calculator.app","iconPngBase64":"AA=="}]}).to_string(),
        )
        .unwrap();
        init(dir.path());
        if cfg!(target_os = "macos") {
            // Cached on disk (not yet fresh): returned immediately; the rescan runs in the background.
            let result = list(false).await.unwrap();
            assert_eq!(result["apps"][0]["bundleId"], "com.apple.calculator");
            assert_eq!(result["scannedAt"], 7);
        }
    }
}
