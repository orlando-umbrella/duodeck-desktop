//! Installed applications for the "Open app" picker: name, bundle id, path and a small icon.
//!
//! macOS: one `osascript` (JXA) process walks /Applications, ~/Applications and
//! /System/Applications (one folder level down, so Utilities is included) and asks NSWorkspace for each
//! icon, drawn at exactly 64 x 64 px (whatever the display's scale), so the reply stays small. The result is cached in memory and in
//! `apps.json` in the data dir, so the picker opens instantly; `refresh: true` rescans.
//! Windows: the Start menu list (`Get-StartApps`: name and AppID, no icons), cached the same way.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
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

/// The largest icon `app.icon` renders, advertised in `engine.info`.
pub const ICON_MAX_SIZE: u64 = 256;
const ICON_MIN_SIZE: u64 = 16;
/// The most base64 one `app.icon` reply carries.
const ICON_MAX_BASE64: usize = 250_000;
/// Rendered icons kept in memory; the cache is emptied when full.
const ICON_CACHE: usize = 64;
/// (bundle id, size) -> the bundle's modification time when it was drawn, and the icon.
type Icons = HashMap<(String, u64), (Option<SystemTime>, String)>;
static ICONS: OnceLock<Mutex<Icons>> = OnceLock::new();
/// One render at a time, however many the phone asks for.
static RENDERING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    if !cfg!(any(target_os = "macos", windows)) {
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
/// Why `app.icon` has no answer, with the protocol's error code.
#[derive(Debug)]
pub struct IconError {
    pub code: &'static str,
    pub message: String,
}
fn icon_error(code: &'static str, message: impl Into<String>) -> IconError {
    IconError {
        code,
        message: message.into(),
    }
}
/// The bundle id and size an `app.icon` request asks for; the size is brought into range.
fn icon_params(params: &Value) -> Result<(&str, u64), IconError> {
    let bundle_id = params["bundleId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| icon_error("invalid_request", "bundleId required"))?;
    let size = match &params["size"] {
        Value::Null => ICON_MAX_SIZE,
        v => v
            .as_u64()
            .ok_or_else(|| icon_error("invalid_request", "size must be a whole number"))?,
    };
    Ok((bundle_id, size.clamp(ICON_MIN_SIZE, ICON_MAX_SIZE)))
}
/// Where the installed app `bundle_id` is, from the scanned list: the phone never names a path.
fn app_path<'a>(apps: &'a Value, bundle_id: &str) -> Option<&'a str> {
    apps.as_array()?
        .iter()
        .find(|app| app["bundleId"] == bundle_id)?["path"]
        .as_str()
}
/// The `app.icon` result: one installed app's icon, drawn from its icns at the size asked for.
pub async fn icon(params: &Value) -> Result<Value, IconError> {
    let (bundle_id, size) = icon_params(params)?;
    let unavailable = |e: anyhow::Error| icon_error("apps_unavailable", format!("{e:#}"));
    let apps = list(false).await.map_err(unavailable)?;
    let path = app_path(&apps["apps"], bundle_id)
        .ok_or_else(|| icon_error("unknown_app", "that app is not installed"))?;
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key = (bundle_id.to_owned(), size);
    let icons = ICONS.get_or_init(Mutex::default);
    let _guard = RENDERING.lock().await;
    let kept = icons
        .lock()
        .unwrap()
        .get(&key)
        .filter(|(at, _)| *at == modified)
        .map(|(_, png)| png.clone());
    let png = match kept {
        Some(png) => png,
        None => {
            let args = ["icon".to_owned(), size.to_string(), path.to_owned()];
            let output = osascript(&args).await.map_err(unavailable)?;
            let png = String::from_utf8_lossy(output.trim_ascii()).into_owned();
            if png.is_empty() || png.len() > ICON_MAX_BASE64 {
                return Err(icon_error(
                    "icon_unavailable",
                    "no usable icon for that app",
                ));
            }
            let mut icons = icons.lock().unwrap();
            if icons.len() >= ICON_CACHE {
                icons.clear();
            }
            icons.insert(key, (modified, png.clone()));
            png
        }
    };
    Ok(json!({"bundleId":bundle_id,"size":size,"iconPngBase64":png}))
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
/// Windows Start menu apps as `{name, bundleId}`: the AppID goes in `bundleId`, which `open-app` starts through
/// `shell:AppsFolder`. Prints a JSON array, an object when there is one app, nothing when there are none.
const WINDOWS_SCRIPT: &str = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
    Get-StartApps | Sort-Object Name | ForEach-Object { @{ name = $_.Name; bundleId = $_.AppID } } | ConvertTo-Json -Compress";
/// Reads the script's output: a list, a single object, or nothing; entries without a name or a usable id are dropped.
fn parse_start_apps(output: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(output);
    let text = text.trim().trim_start_matches('\u{feff}');
    let found: Vec<Value> = match serde_json::from_str(text) {
        Ok(Value::Array(list)) => list,
        Ok(one @ Value::Object(_)) => vec![one],
        _ if text.is_empty() => vec![],
        _ => bail!("the Start menu list was not JSON"),
    };
    let mut seen = std::collections::HashSet::new();
    let apps: Vec<Value> = found
        .into_iter()
        .filter(|app| {
            let (name, id) = (
                app["name"].as_str().unwrap_or(""),
                app["bundleId"].as_str().unwrap_or(""),
            );
            !name.is_empty() && crate::computer::valid_app_id(id) && seen.insert(id.to_owned())
        })
        .map(|app| json!({"name":app["name"],"bundleId":app["bundleId"]}))
        .collect();
    Ok(Value::Array(apps))
}
async fn scan_windows() -> Result<Value> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut command = Command::new(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS_SCRIPT])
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
    parse_start_apps(&output.stdout)
}
async fn scan() -> Result<Value> {
    if cfg!(windows) {
        return scan_windows().await;
    }
    // osascript prints the returned JSON string followed by a newline.
    let output = osascript(&roots()).await?;
    let apps: Value = serde_json::from_slice(output.trim_ascii())?;
    Ok(apps)
}
/// Runs the JXA script with `args` and returns what it printed.
async fn osascript(args: &[String]) -> Result<Vec<u8>> {
    let mut command = Command::new("/usr/bin/osascript");
    command
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .args(args)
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
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn start_menu_output_becomes_an_app_list() {
        let one = br#"{"name":"Notepad","bundleId":"Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"}"#;
        assert_eq!(parse_start_apps(one).unwrap().as_array().unwrap().len(), 1);
        let many = "\u{feff}[{\"name\":\"B\",\"bundleId\":\"x!App\"},{\"name\":\"B again\",\"bundleId\":\"x!App\"},{\"name\":\"\",\"bundleId\":\"y\"},{\"name\":\"Bad\",\"bundleId\":\"a&calc\"}]";
        let apps = parse_start_apps(many.as_bytes()).unwrap();
        assert_eq!(apps, json!([{"name":"B","bundleId":"x!App"}]));
        assert_eq!(parse_start_apps(b"").unwrap(), json!([]));
        assert!(parse_start_apps(b"oops").is_err());
    }
    /// The real Start menu on the Windows runner: the script runs and every entry is a name and a safe id.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_start_menu_lists_apps() {
        let apps = scan_windows().await.unwrap();
        assert!(!apps.as_array().unwrap().is_empty(), "no Start menu apps");
    }
    #[test]
    fn script_defines_run() {
        assert!(SCRIPT.contains("function run(argv)"));
    }
    #[test]
    fn icon_requests_are_validated_and_capped() {
        let ask = |params: Value| {
            icon_params(&params)
                .map(|(id, size)| (id.to_owned(), size))
                .map_err(|e| e.code)
        };
        assert_eq!(
            ask(json!({"bundleId":"dev.bb.desktop","size":1024})),
            Ok(("dev.bb.desktop".to_owned(), 256))
        );
        assert_eq!(ask(json!({"bundleId":"a.b"})), Ok(("a.b".to_owned(), 256)));
        assert_eq!(
            ask(json!({"bundleId":"a.b","size":1})),
            Ok(("a.b".to_owned(), 16))
        );
        assert_eq!(ask(json!({"size":256})), Err("invalid_request"));
        assert_eq!(
            ask(json!({"bundleId":"a.b","size":"big"})),
            Err("invalid_request")
        );
    }
    #[test]
    fn icons_are_only_read_from_installed_apps() {
        let apps = json!([{"bundleId":"com.apple.calculator","path":"/System/Applications/Calculator.app"}]);
        assert_eq!(
            app_path(&apps, "com.apple.calculator"),
            Some("/System/Applications/Calculator.app")
        );
        assert_eq!(app_path(&apps, "com.example.missing"), None);
        assert_eq!(app_path(&apps, "/System/Applications/Calculator.app"), None);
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
