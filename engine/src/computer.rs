//! Computer actions use fixed programs and argument arrays, never a shell.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};
use tokio::process::Command;
pub const PLUGIN_ID: &str = "com.duodeck.computer";
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
const DIAL: &[&str] = &["Encoder"];
// Volume and brightness also run as keys: their `mode` setting (volume mute, up and down; brightness up and down).
const DIAL_KEY: &[&str] = &["Encoder", "Keypad"];
/// The older built-ins, run by [`execute_for`]; their forms are in [`DECLARED`]. New ones go in `builtins/`.
pub(crate) const BUILTINS: &[Builtin] = &[
    old("open-app", "Open app", MAC_WINDOWS, KEY, false),
    old("paste", "Paste text", MAC_WINDOWS, KEY, true),
    old("hotkey", "Hotkey", MAC_WINDOWS, KEY, true),
    old("media", "Media", MAC_WINDOWS, KEY, true),
    old("volume", "System volume", MAC_WINDOWS, DIAL_KEY, false),
    old(
        "brightness",
        "Screen brightness",
        MAC_WINDOWS,
        DIAL_KEY,
        false,
    ),
    old("scrub", "Media scrub", MAC_WINDOWS, DIAL, false),
    old("cpu", "CPU", MAC_WINDOWS, KEY, false),
    old("memory", "Memory", MAC_WINDOWS, KEY, false),
    old("disk", "Disk", MAC_WINDOWS, KEY, false),
    old("battery", "Battery", MAC_WINDOWS, KEY, false),
    old("network", "Network", MAC_WINDOWS, KEY, false),
    old("now-playing", "Now playing", MAC_WINDOWS, KEY, false),
    old("appearance", "Appearance", MAC_WINDOWS, KEY, false),
    // Locking or sleeping ends the user's session: a phone may ask for Face ID or a passcode first. The engine itself never
    // changes how the action runs.
    Builtin {
        sensitive: true,
        ..old("screen", "Lock or sleep screen", MAC_WINDOWS, KEY, false)
    },
];
const fn old(
    id: &'static str,
    name: &'static str,
    os: &'static [&'static str],
    controllers: &'static [&'static str],
    accessibility: bool,
) -> Builtin {
    Builtin {
        id,
        name,
        os,
        controllers,
        sensitive: false,
        accessibility,
        declared: None,
        run: None,
    }
}
fn builtin(action: &str) -> Option<&'static Builtin> {
    crate::builtins::get(action.strip_prefix(PLUGIN_ID)?.strip_prefix('.')?)
}
/// Built-ins a phone should confirm before running (`sensitive` in `engine.info`).
#[cfg(test)]
fn is_sensitive(id: &str) -> bool {
    crate::builtins::get(id).is_some_and(|b| b.sensitive)
}
/// The controllers a built-in action can sit on.
pub fn controllers(action: &str) -> &'static [&'static str] {
    builtin(action).map_or(KEY, |b| b.controllers)
}
pub fn is_action(action: &str) -> bool {
    builtin(action).is_some()
}
/// Whether this computer can run a built-in: the entry names this system. Brightness also needs a laptop panel.
fn available(b: &Builtin) -> bool {
    b.os.contains(&std::env::consts::OS)
        && (b.id != "brightness" || crate::knobs::has_builtin_display())
}
pub fn info() -> Value {
    json!({"id":PLUGIN_ID,"name":"Computer","icon":null,"version":crate::host::ENGINE_VERSION,"builtin":true,"actions":crate::builtins::all().map(|b| {
        let mut action = json!({"uuid":format!("{PLUGIN_ID}.{}", b.id),"name":b.name,"description":crate::builtins::describe(b.id),"icon":null,"keyImage":null,"controllers":b.controllers,"available":available(b),"requiresAccessibility":b.accessibility,"sensitive":b.sensitive});
        if let Some(declared) = DECLARED.get(b.id) {
            action["duodeck"] = declared.clone();
        }
        action
    }).collect::<Vec<_>>()})
}
/// macOS virtual key codes (ANSI layout) a hotkey can send, as `(code, name)`.
const HOTKEY_KEYS: &[(u8, &str)] = &[
    (0, "A"),
    (11, "B"),
    (8, "C"),
    (2, "D"),
    (14, "E"),
    (3, "F"),
    (5, "G"),
    (4, "H"),
    (34, "I"),
    (38, "J"),
    (40, "K"),
    (37, "L"),
    (46, "M"),
    (45, "N"),
    (31, "O"),
    (35, "P"),
    (12, "Q"),
    (15, "R"),
    (1, "S"),
    (17, "T"),
    (32, "U"),
    (9, "V"),
    (13, "W"),
    (7, "X"),
    (16, "Y"),
    (6, "Z"),
    (29, "0"),
    (18, "1"),
    (19, "2"),
    (20, "3"),
    (21, "4"),
    (23, "5"),
    (22, "6"),
    (26, "7"),
    (28, "8"),
    (25, "9"),
    (36, "Return"),
    (48, "Tab"),
    (49, "Space"),
    (51, "Delete"),
    (53, "Escape"),
    (123, "Left arrow"),
    (124, "Right arrow"),
    (125, "Down arrow"),
    (126, "Up arrow"),
    (27, "-"),
    (24, "="),
    (33, "["),
    (30, "]"),
    (41, ";"),
    (39, "'"),
    (43, ","),
    (47, "."),
    (44, "/"),
    (42, "\\"),
    (50, "`"),
    (122, "F1"),
    (120, "F2"),
    (99, "F3"),
    (118, "F4"),
    (96, "F5"),
    (97, "F6"),
    (98, "F7"),
    (100, "F8"),
    (101, "F9"),
    (109, "F10"),
    (103, "F11"),
    (111, "F12"),
    (115, "Home"),
    (119, "End"),
    (116, "Page up"),
    (121, "Page down"),
    (117, "Forward delete"),
];
/// What a key is called on this computer: the macOS names, except where Windows prints something else on the keycap.
fn key_label(name: &str) -> &str {
    match (cfg!(windows), name) {
        (true, "Return") => "Enter",
        (true, "Delete") => "Backspace",
        (true, "Forward delete") => "Delete",
        _ => name,
    }
}
/// The built-ins' settings and icons in the same declared form plugins use (`declared.rs`), so the phone
/// can draw every form from data. Live tiles keep their own `value` kinds ("Live tile values"), so no
/// built-in declares `Live`. Checked by a test: every entry parses and validates.
/// The modifiers a hotkey offers. The values are the protocol's; Windows labels them as its keys are named:
/// `command` is Ctrl there, `option` is Alt, and `windows` is the Windows key (`control` would repeat Ctrl).
fn modifier_options() -> Value {
    if cfg!(windows) {
        json!([{"value":"command","label":"Ctrl"},{"value":"shift","label":"Shift"},
            {"value":"option","label":"Alt"},{"value":"windows","label":"Windows"}])
    } else {
        json!([{"value":"command","label":"Command"},{"value":"shift","label":"Shift"},
            {"value":"option","label":"Option"},{"value":"control","label":"Control"}])
    }
}
static DECLARED: std::sync::LazyLock<std::collections::HashMap<&'static str, Value>> =
    std::sync::LazyLock::new(|| {
        let keys: Vec<Value> = HOTKEY_KEYS
            .iter()
            .map(|(code, name)| json!({"value": code, "label": key_label(name)}))
            .collect();
        let mode = |options: &[(&str, &str)], default: &str| {
            json!({"key":"mode","type":"enum","label":"Mode","default":default,
                "options":options.iter().map(|(v,l)| json!({"value":v,"label":l})).collect::<Vec<_>>()})
        };
        let entries = vec![
            (
                "open-app",
                json!({"Settings":[{"key":"bundleId","type":"app","label":"App","required":true}],"Icon":"app-window"}),
            ),
            (
                "paste",
                json!({"Settings":[{"key":"text","type":"text","label":"Text","required":true}],"Icon":"clipboard"}),
            ),
            (
                "hotkey",
                json!({"Settings":[
                {"key":"keyCode","type":"enum","label":"Key","required":true,"options":keys},
                {"key":"modifiers","type":"enum","label":"Modifiers","multiple":true,"options":modifier_options()}
            ],"Icon":"keyboard"}),
            ),
            (
                "media",
                json!({"Settings":[{"key":"command","type":"enum","label":"Command","default":"playPause","options":[
                {"value":"playPause","label":"Play/Pause"},{"value":"next","label":"Next"},{"value":"previous","label":"Previous"}]}],"Icon":"play-pause"}),
            ),
            ("volume", json!({"Icon":"speaker-high"})),
            ("brightness", json!({"Icon":"sun"})),
            ("scrub", json!({"Icon":"fast-forward"})),
            ("cpu", json!({"Icon":"cpu"})),
            ("memory", json!({"Icon":"chart-pie"})),
            ("disk", json!({"Icon":"hard-drive"})),
            ("battery", json!({"Icon":"battery-full"})),
            ("network", json!({"Icon":"wifi-high"})),
            ("now-playing", json!({"Icon":"vinyl-record"})),
            ("appearance", json!({"Icon":"moon"})),
            (
                "screen",
                json!({"Settings":[mode(&[("lock","Lock"),("sleep-display","Sleep display")],"lock")],"Icon":"lock"}),
            ),
        ];
        let own = crate::builtins::all().filter_map(|b| Some((b.id, b.declared?())));
        entries
            .into_iter()
            .chain(own)
            .map(|(id, value)| {
                let declared = crate::declared::Declared::from_manifest_json(value)
                    .unwrap_or_else(|e| panic!("built-in {id} declaration: {e:#}"));
                (id, declared.to_json())
            })
            .collect()
    });
#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}
#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: *const std::ffi::c_void;
    static kCFBooleanTrue: *const std::ffi::c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn AXIsProcessTrustedWithOptions(options: *const std::ffi::c_void) -> bool;
    fn CFDictionaryCreate(
        allocator: *const std::ffi::c_void,
        keys: *const *const std::ffi::c_void,
        values: *const *const std::ffi::c_void,
        count: isize,
        key_callbacks: *const u8,
        value_callbacks: *const u8,
    ) -> *const std::ffi::c_void;
}
/// Asks macOS to list this process under Privacy & Security > Accessibility and show its prompt.
/// The engine is the only DuoDeck process that asks (it posts the events). In the installed app it runs
/// as the helper app "DuoDeck", so that is the single entry the user sees; the menu-bar app never asks.
pub fn request_accessibility() -> bool {
    #[cfg(target_os = "macos")]
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let options = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let trusted = AXIsProcessTrustedWithOptions(options);
        CFRelease(options);
        trusted
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Windows needs no permission to post input (only elevated windows refuse it).
        cfg!(windows)
    }
}
/// 0 = not sampled yet, 1 = not trusted, 2 = trusted.
#[cfg(target_os = "macos")]
static ACCESSIBILITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Unix ms of the last physical input, as last sampled; 0 = unknown.
#[cfg(target_os = "macos")]
static LAST_INPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// System calls that talk to other daemons (`AXIsProcessTrusted` asks tccd; the HID idle time asks the
/// window server) can block for a long time in some sessions (launchd, SSH, a busy daemon). They used
/// to run inside `engine.info` under the global host lock and in each phone's socket loop: one slow
/// answer stalled every phone's pings and `slots.show`, and the app then dropped the connection.
/// One background thread samples both every 250 ms; callers only read the results. A call that hangs
/// leaves the last values in place and blocks nothing else.
#[cfg(target_os = "macos")]
fn start_sampler() {
    use std::sync::{Once, atomic::Ordering};
    static SAMPLER: Once = Once::new();
    SAMPLER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("duodeck-sampler".into())
            .spawn(|| {
                let mut tick = 0u64;
                loop {
                    if tick.is_multiple_of(4) {
                        let trusted = unsafe { AXIsProcessTrusted() };
                        ACCESSIBILITY.store(if trusted { 2 } else { 1 }, Ordering::Relaxed);
                    }
                    // HID system state, any input event: seconds since the last physical input.
                    let idle = unsafe { CGEventSourceSecondsSinceLastEventType(1, u32::MAX) };
                    if idle.is_finite()
                        && idle >= 0.0
                        && let Ok(now) =
                            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    {
                        let at = ((now.as_secs_f64() - idle).max(0.0) * 1000.0) as u64;
                        LAST_INPUT.store(at, Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    tick = tick.wrapping_add(1);
                }
            });
    });
}
/// A fresh answer from this process. Only for `--accessibility-probe`; the engine reads the sampler.
pub fn accessibility_now() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { AXIsProcessTrusted() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Windows needs no permission to post input (only elevated windows refuse it).
        cfg!(windows)
    }
}
/// The last sample without ever waiting; false until there is one.
pub fn accessibility_sample() -> bool {
    #[cfg(target_os = "macos")]
    {
        start_sampler();
        ACCESSIBILITY.load(std::sync::atomic::Ordering::Relaxed) == 2
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Windows needs no permission to post input (only elevated windows refuse it).
        cfg!(windows)
    }
}
/// Whether macOS Accessibility is granted to this process (at most ~1 s old).
pub fn accessibility() -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        start_sampler();
        // Only the very first call can find no sample yet; startup does this once, before any phone connects.
        let started = std::time::Instant::now();
        while ACCESSIBILITY.load(Ordering::Relaxed) == 0
            && started.elapsed() < std::time::Duration::from_millis(500)
        {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        ACCESSIBILITY.load(Ordering::Relaxed) == 2
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Windows needs no permission to post input (only elevated windows refuse it).
        cfg!(windows)
    }
}
#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    fn CGEventCreateKeyboardEvent(
        source: *const std::ffi::c_void,
        key: u16,
        down: bool,
    ) -> *mut std::ffi::c_void;
    fn CGEventSetFlags(event: *mut std::ffi::c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
}
#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const std::ffi::c_void);
}
/// Unix ms of the last physical keyboard/mouse input on this Mac, or `None` if unknown (≤250 ms old).
pub fn last_input_at() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        start_sampler();
        Some(LAST_INPUT.load(std::sync::atomic::Ordering::Relaxed)).filter(|at| *at > 0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
pub(crate) fn send_key(code: u16, flags: u64) -> Result<()> {
    key(code, flags)
}
pub(crate) fn key(key: u16, flags: u64) -> Result<()> {
    #[cfg(target_os = "macos")]
    unsafe {
        for down in [true, false] {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
            if event.is_null() {
                bail!("could not create keyboard event");
            }
            CGEventSetFlags(event, flags);
            CGEventPost(0, event);
            CFRelease(event);
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        crate::input::tap(key, flags)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (key, flags);
        bail!("macOS required")
    }
}
pub(crate) fn key_state(key: u16, flags: u64, down: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    unsafe {
        let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
        if event.is_null() {
            bail!("could not create keyboard event");
        }
        CGEventSetFlags(event, flags);
        CGEventPost(0, event);
        CFRelease(event);
        Ok(())
    }
    #[cfg(windows)]
    {
        let _ = flags;
        crate::input::key_state(key, down)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (key, flags, down);
        bail!("macOS or Windows required")
    }
}
/// Reverse-DNS style identifiers only: nothing that `open` could read as a flag.
fn valid_bundle_id(id: &str) -> bool {
    id.len() <= 255
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}
/// A Start menu AppID (`Microsoft.WindowsNotepad_8wekyb3d8bbwe!App`, or a path for a classic app). It is passed to
/// explorer as one argument, never a shell, but only characters real ids use are accepted.
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && !id.contains("..")
        && id.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '.' | '-'
                        | '_'
                        | '!'
                        | '{'
                        | '}'
                        | '\\'
                        | ' '
                        | '('
                        | ')'
                        | ','
                        | '+'
                        | ':'
                        | '\''
                )
        })
}
pub(crate) fn text<'a>(settings: &'a Value, field: &str) -> Result<&'a str> {
    settings[field]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .with_context(|| format!("{field} must be a nonempty string"))
}
/// Starts a Start menu app. explorer exits 1 even when it launched the app, so only a failure to run it is an error.
async fn open_start_app(id: &str) -> Result<()> {
    explorer_open(&format!("shell:AppsFolder\\{id}")).await
}

/// The program or shortcut a Windows `open-app` key names, ready to start: `%VAR%`s expanded through `var`, then it must be a
/// local drive path (no `\\server` share, no relative path, no `..`) to a `.exe` or `.lnk`. The path is the whole value: there are
/// no arguments, and nothing here is ever given to a shell. The key may come from a file someone else made.
fn windows_app_path(raw: &str, var: impl Fn(&str) -> Option<String>) -> Result<String> {
    if raw.len() > 1000
        || raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '?' | '*'))
    {
        bail!("app is not a path");
    }
    let mut path = String::new();
    let mut rest = raw.trim();
    while let Some(start) = rest.find('%') {
        let end = rest[start + 1..]
            .find('%')
            .context("app has an unclosed %")?
            + start
            + 1;
        let name = &rest[start + 1..end];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            bail!("app has a bad %variable%");
        }
        path.push_str(&rest[..start]);
        path.push_str(&var(name).with_context(|| format!("%{name}% is not set"))?);
        rest = &rest[end + 1..];
    }
    path.push_str(rest);
    let bytes = path.as_bytes();
    if !(bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
    {
        bail!("app must be a full path on a local drive, not a network share");
    }
    if path[2..].contains(':')
        || path.contains('%')
        || path.split(['\\', '/']).any(|part| part == "..")
    {
        bail!("app is not a plain path");
    }
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    if !matches!(ext.as_str(), "exe" | "lnk") {
        bail!("Open app starts .exe programs and .lnk shortcuts; Open file opens documents");
    }
    Ok(path)
}

async fn start_windows_app(raw: &str) -> Result<()> {
    let path = windows_app_path(raw, |name| std::env::var(name).ok())?;
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        bail!("{path} was not found");
    }
    explorer_open(&path).await
}

/// `explorer.exe <target>` as one argument (no shell): starts a program, a shortcut or a Start menu app. Its exit code means nothing.
async fn explorer_open(target: &str) -> Result<()> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        Command::new(format!("{root}\\explorer.exe"))
            .arg(target)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .status(),
    )
    .await
    .context("action timed out")?
    .context("cannot run explorer")?;
    Ok(())
}
pub(crate) async fn run(program: &str, args: &[&str]) -> Result<()> {
    if !cfg!(any(target_os = "macos", windows)) {
        bail!("computer actions require macOS or Windows");
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let status = tokio::time::timeout(std::time::Duration::from_secs(30), command.status())
        .await
        .context("action timed out")??;
    if !status.success() {
        bail!("{program} failed: {status}");
    }
    Ok(())
}
// ---- appearance (Light/Dark) -----------------------------------------------------------------------------

/// Toggles the appearance through System Events; `osascript` triggers the macOS Automation prompt
/// (for System Events) once, on the first run.
#[cfg_attr(windows, allow(dead_code))]
const APPEARANCE_TOGGLE: (&str, &[&str]) = (
    "/usr/bin/osascript",
    &[
        "-e",
        "tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode",
    ],
);
/// `defaults read -g AppleInterfaceStyle` prints `Dark` in dark mode; a light Mac has no such key at
/// all, so a failed read means light.
#[cfg_attr(windows, allow(dead_code))]
const APPEARANCE_STYLE: (&str, &[&str]) =
    ("/usr/bin/defaults", &["read", "-g", "AppleInterfaceStyle"]);

/// What one runner command returned: the program's output, or `None` when it failed or timed out.
pub(crate) type Output = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Where the appearance commands run: the real [`System`] spawns a fixed program with an argument
/// array (no shell); tests record the argv and answer from a script of outputs.
pub(crate) trait Runner: Send + Sync {
    fn capture(&self, program: &str, args: &[&str]) -> Output;
}

/// The exact fixed program and argument array one screen mode runs — never a shell, never assembled
/// from settings. Both commands only affect this user's own Mac; neither ever shuts down, restarts or logs out.
#[derive(Debug, PartialEq, Eq)]
pub struct ScreenCommand {
    pub program: &'static str,
    pub args: &'static [&'static str],
}
/// Locks the login screen (the fast-user-switch session suspend); needs no extra permission such as Accessibility.
const LOCK_SCREEN: ScreenCommand = ScreenCommand {
    program: "/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession",
    args: &["-suspend"],
};
/// Puts only the displays to sleep; the Mac itself stays on.
const SLEEP_DISPLAY: ScreenCommand = ScreenCommand {
    program: "/usr/bin/pmset",
    args: &["displaysleepnow"],
};
impl ScreenCommand {
    /// `mode` defaults to `lock` when absent; any other value does nothing and returns an error.
    pub fn parse(settings: &Value) -> Result<Self> {
        Ok(match settings.get("mode") {
            None | Some(Value::Null) => LOCK_SCREEN,
            Some(Value::String(mode)) => match mode.as_str() {
                "lock" => LOCK_SCREEN,
                "sleep-display" => SLEEP_DISPLAY,
                other => bail!("screen mode must be lock or sleep-display, not {other:?}"),
            },
            Some(_) => bail!("screen mode must be lock or sleep-display"),
        })
    }
}
/// Runs the screen mode's command through a caller-supplied runner. The seam lets unit tests capture
/// the exact command per mode with a fake; the real path uses the same `run` helper as every other action.
#[cfg_attr(windows, allow(dead_code))]
pub async fn execute_screen_with<F, Fut>(settings: &Value, run_with: F) -> Result<()>
where
    F: FnOnce(&'static str, &'static [&'static str]) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let command = ScreenCommand::parse(settings)?;
    run_with(command.program, command.args).await
}
/// No confirmation is asked: a press runs the command directly (it only affects the user's own Mac/PC).
async fn execute_screen(settings: &Value) -> Result<()> {
    #[cfg(windows)]
    {
        let cmd = ScreenCommand::parse(settings)?;
        let sleep_display = cmd == SLEEP_DISPLAY;
        tokio::task::spawn_blocking(move || win_screen(sleep_display)).await?
    }
    #[cfg(not(windows))]
    {
        execute_screen_with(settings, run).await
    }
}

#[cfg(windows)]
fn win_screen(sleep_display: bool) -> Result<()> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn LockWorkStation() -> i32;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
    if sleep_display {
        const HWND_BROADCAST: *mut c_void = 0xFFFF as *mut c_void;
        const WM_SYSCOMMAND: u32 = 0x0112;
        const SC_MONITORPOWER: usize = 0xF170;
        if unsafe { PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER, 2) } == 0 {
            bail!("Windows refused to sleep the display");
        }
        Ok(())
    } else {
        if unsafe { LockWorkStation() } == 0 {
            bail!("Windows refused to lock the workstation");
        }
        Ok(())
    }
}

#[cfg(windows)]
const PERSONALIZE_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// Reads whether Windows AppsUseLightTheme is 0 (dark). Defaults to light on error.
#[cfg(windows)]
pub(crate) fn win_is_dark() -> bool {
    use std::{ffi::c_void, ptr::null_mut};
    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const KEY_READ: u32 = 0x20019;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            key: *mut c_void,
            subkey: *const u16,
            options: u32,
            sam: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn RegQueryValueExW(
            key: *mut c_void,
            name: *const u16,
            reserved: *const u32,
            kind: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }
    let subkey: Vec<u16> = PERSONALIZE_SUBKEY.encode_utf16().chain([0]).collect();
    let value: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain([0]).collect();
    let mut handle = null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut handle) } != 0 {
        return false;
    }
    let mut data = 1u32;
    let mut len = 4u32;
    let status = unsafe {
        RegQueryValueExW(
            handle,
            value.as_ptr(),
            std::ptr::null(),
            null_mut(),
            (&mut data as *mut u32).cast::<u8>(),
            &mut len,
        )
    };
    unsafe { RegCloseKey(handle) };
    status == 0 && data == 0
}

#[cfg(windows)]
fn win_toggle_appearance() -> Result<()> {
    use std::{ffi::c_void, ptr::null_mut};
    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_DWORD: u32 = 4;
    const HWND_BROADCAST: *mut c_void = 0xFFFF as *mut c_void;
    const WM_SETTINGCHANGE: u32 = 0x001A;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            key: *mut c_void,
            subkey: *const u16,
            options: u32,
            sam: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn RegSetValueExW(
            key: *mut c_void,
            name: *const u16,
            reserved: u32,
            kind: u32,
            data: *const u8,
            len: u32,
        ) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageTimeoutW(
            hwnd: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }
    let next: u32 = if win_is_dark() { 1 } else { 0 };
    let subkey: Vec<u16> = PERSONALIZE_SUBKEY.encode_utf16().chain([0]).collect();
    let mut handle = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut handle,
        )
    };
    if status != 0 {
        bail!("could not open Windows Personalize registry key (error {status})");
    }
    let bytes = next.to_le_bytes();
    for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let err = unsafe { RegSetValueExW(handle, wide.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4) };
        if err != 0 {
            unsafe { RegCloseKey(handle) };
            bail!("could not update {name} (error {err})");
        }
    }
    unsafe { RegCloseKey(handle) };
    let param: Vec<u16> = "ImmersiveColorSet".encode_utf16().chain([0]).collect();
    let mut ignored = 0usize;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            param.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            &mut ignored,
        );
    }
    Ok(())
}

/// The real runner; a 30 s timeout, like every other program action.
pub(crate) struct System;
impl Runner for System {
    fn capture(&self, program: &str, args: &[&str]) -> Output {
        // Owned copies: the future outlives the caller's borrows.
        let program = program.to_owned();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        Box::pin(async move {
            let mut command = Command::new(&program);
            command
                .args(&args)
                .kill_on_drop(true)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
                .await
                .ok()?
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        })
    }
}

/// The Mac's current appearance: true = dark. `Dark` means dark; a missing key means light.
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_appearance(output: Option<&str>) -> bool {
    output.is_some_and(|out| out.trim() == "Dark")
}

/// Reads the current appearance through `runner`.
#[cfg_attr(windows, allow(dead_code))]
pub async fn appearance(runner: &dyn Runner) -> bool {
    parse_appearance(
        runner
            .capture(APPEARANCE_STYLE.0, APPEARANCE_STYLE.1)
            .await
            .as_deref(),
    )
}

/// Opens an http(s) link in the default browser.
#[cfg(windows)]
pub(crate) async fn open_url(url: &str) -> Result<()> {
    // `rundll32` exits 0 on success; `explorer.exe <url>` exits 1 even when it worked. A fixed program and an
    // argument array, never a shell; the caller has checked that `url` starts with http(s)://.
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    run(
        &format!(r"{root}\System32\rundll32.exe"),
        &["url.dll,FileProtocolHandler", url],
    )
    .await
}
#[cfg(not(windows))]
pub(crate) async fn open_url(url: &str) -> Result<()> {
    run("/usr/bin/open", &["--", url]).await
}
/// Puts `value` on the clipboard without pasting it.
#[cfg(windows)]
pub(crate) async fn copy_text(value: &str) -> Result<()> {
    let value = value.to_owned();
    tokio::task::spawn_blocking(move || crate::input::set_clipboard(&value)).await?
}
#[cfg(not(windows))]
pub(crate) async fn copy_text(value: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let limit = std::time::Duration::from_secs(10);
    let mut stdin = child.stdin.take().unwrap();
    tokio::time::timeout(limit, stdin.write_all(value.as_bytes()))
        .await
        .context("clipboard write timed out")??;
    drop(stdin);
    if !tokio::time::timeout(limit, child.wait())
        .await
        .context("clipboard write timed out")??
        .success()
    {
        bail!("clipboard write failed");
    }
    Ok(())
}
/// Puts `value` on the clipboard and pastes it into the focused app.
async fn paste(value: &str) -> Result<()> {
    copy_text(value).await?;
    // Command is the shortcut key on both systems: Control+V on Windows.
    key(9, 1 << 20)
}

/// A media key for whatever app is playing: play/pause, next or previous.
#[cfg(windows)]
async fn media(command: &str) -> Result<()> {
    use crate::input::SystemKey;
    crate::input::tap_system(match command {
        "playPause" => SystemKey::PlayPause,
        "next" => SystemKey::Next,
        "previous" => SystemKey::Previous,
        _ => bail!("media command must be playPause, next or previous"),
    })
}
#[cfg(not(windows))]
async fn media(command: &str) -> Result<()> {
    let code = match command {
        "playPause" => 16,
        "next" => 17,
        "previous" => 18,
        _ => bail!("media command must be playPause, next or previous"),
    };
    // AppKit creates the standard NX_SYSDEFINED media key events, for the active media app.
    let script = format!(
        "ObjC.import('AppKit'); ObjC.import('CoreGraphics'); for (const state of [10,11]) {{ const e=$.NSEvent.otherEventWithTypeLocationModifierFlagsTimestampWindowNumberContextSubtypeData1Data2(14,$.NSMakePoint(0,0),0,0,0,null,8,({code}<<16)|(state<<8),-1); $.CGEventPost(0,e.CGEvent); }}"
    );
    run("/usr/bin/osascript", &["-l", "JavaScript", "-e", &script]).await
}

pub async fn execute(action: &str, settings: &Value) -> Result<()> {
    execute_for(action, settings, accessibility(), &System).await
}
pub async fn release(action: &str, settings: &Value) -> Result<()> {
    if action == "com.duodeck.computer.push-to-talk" {
        return crate::builtins::network::release_push_to_talk(settings).await;
    }
    Ok(())
}
/// `trusted` is the sampled macOS Accessibility state; `runner` is where the appearance commands run
/// (the real [`System`] process spawn, or a fake in tests).
async fn execute_for(
    action: &str,
    settings: &Value,
    trusted: bool,
    runner: &dyn Runner,
) -> Result<()> {
    let b = builtin(action).context("unknown built-in action")?;
    if b.accessibility && !trusted {
        bail!(
            "macOS Accessibility permission required; enable DuoDeck in System Settings > Privacy & Security > Accessibility"
        );
    }
    if let Some(run) = b.run {
        return run(settings).await;
    }
    match b.id {
        "open-app" => {
            // `bundleId` (from engine.apps) is the stable choice; `app` (a name or path) still works.
            if let Some(id) = settings["bundleId"].as_str().filter(|s| !s.is_empty()) {
                if cfg!(windows) {
                    if !valid_app_id(id) {
                        bail!("bundleId is not a Start menu app id");
                    }
                    return open_start_app(id).await;
                }
                if !valid_bundle_id(id) {
                    bail!("bundleId must look like com.example.App");
                }
                run("/usr/bin/open", &["-b", id]).await
            } else if cfg!(windows) {
                start_windows_app(text(settings, "app")?).await
            } else {
                run("/usr/bin/open", &["-a", text(settings, "app")?]).await
            }
        }
        "paste" => paste(settings["text"].as_str().context("text must be a string")?).await,
        "hotkey" => {
            let code = settings["keyCode"]
                .as_u64()
                .filter(|n| *n <= 127)
                .context("keyCode must be a macOS virtual key code (0..127)")?;
            let mut flags = 0;
            if let Some(modifiers) = settings.get("modifiers") {
                for modifier in modifiers.as_array().context("modifiers must be an array")? {
                    flags |= match modifier.as_str() {
                        Some("command") => 1 << 20,
                        Some("shift") => 1 << 17,
                        Some("option") => 1 << 19,
                        Some("control") => 1 << 18,
                        Some("windows") if cfg!(windows) => 1 << 40,
                        _ => bail!("unknown modifier"),
                    };
                }
            }
            key(code as u16, flags)
        }
        "volume" => {
            let mode = crate::knobs::volume_mode(settings)?;
            crate::knobs::press_volume(mode, crate::knobs::core_audio()).await
        }
        "brightness" => {
            let mode = crate::knobs::brightness_mode(settings)?;
            crate::knobs::press_brightness(mode, crate::knobs::mac_brightness()).await
        }
        "scrub" => bail!("dial actions run from a dial"),
        "screen" => execute_screen(settings).await,
        "media" => media(text(settings, "command")?).await,
        // The live value is sampled by `tiles`; the key itself does nothing.
        "cpu" | "memory" | "disk" | "battery" | "network" => Ok(()),
        "now-playing" => crate::tiles::play_pause().await,
        "appearance" => {
            #[cfg(windows)]
            {
                let _ = runner;
                tokio::task::spawn_blocking(win_toggle_appearance).await?
            }
            #[cfg(not(windows))]
            match runner
                .capture(APPEARANCE_TOGGLE.0, APPEARANCE_TOGGLE.1)
                .await
            {
                Some(_) => Ok(()),
                None => bail!("toggling the appearance failed (Automation permission?)"),
            }
        }
        _ => bail!("unknown built-in action"),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn permission_denial_precedes_any_input_or_clipboard_operation() {
        for (kind, settings) in [
            ("paste", json!({"text":"should never reach clipboard"})),
            ("hotkey", json!({"keyCode":9,"modifiers":["command"]})),
            ("media", json!({"command":"playPause"})),
        ] {
            let error = execute_for(&format!("{PLUGIN_ID}.{kind}"), &settings, false, &System)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Accessibility permission required")
            );
        }
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    /// Records every command it is handed and answers from a queue of outputs; the fake used only by tests.
    struct Fake {
        ran: Mutex<Vec<(String, Vec<String>)>>,
        outputs: Mutex<VecDeque<Option<String>>>,
    }
    impl Fake {
        fn new(outputs: Vec<Option<String>>) -> Self {
            Fake {
                ran: Mutex::new(Vec::new()),
                outputs: Mutex::new(outputs.into()),
            }
        }
    }
    impl Runner for Fake {
        fn capture(&self, program: &str, args: &[&str]) -> Output {
            self.ran.lock().unwrap().push((
                program.to_owned(),
                args.iter().map(|a| a.to_string()).collect(),
            ));
            let answer = self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Some(String::new()));
            Box::pin(async move { answer })
        }
    }
    #[cfg(not(windows))]
    fn toggle_command() -> (String, Vec<String>) {
        (
            "/usr/bin/osascript".to_owned(),
            vec![
                "-e".to_owned(),
                "tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode"
                    .to_owned(),
            ],
        )
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_press_runs_the_exact_system_events_toggle() {
        // The appearance key needs no Accessibility permission, so a press works untrusted.
        let fake = Fake::new(vec![Some(String::new())]);
        execute_for("com.duodeck.computer.appearance", &json!({}), false, &fake)
            .await
            .unwrap();
        assert_eq!(fake.ran.lock().unwrap().as_slice(), [toggle_command()]);
        // A refused toggle (Automation permission) reports the failure.
        let refused = Fake::new(vec![None]);
        let error = execute_for(
            "com.duodeck.computer.appearance",
            &json!({}),
            false,
            &refused,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("toggling the appearance failed"));
    }

    #[tokio::test]
    async fn dark_comes_from_the_defaults_key_and_light_from_its_absence() {
        let dark = Fake::new(vec![Some("Dark\n".into())]);
        assert!(appearance(&dark).await);
        assert_eq!(
            dark.ran.lock().unwrap().as_slice(),
            [(
                "/usr/bin/defaults".to_owned(),
                vec![
                    "read".to_owned(),
                    "-g".to_owned(),
                    "AppleInterfaceStyle".to_owned()
                ]
            )]
        );
        // A light Mac has no AppleInterfaceStyle key, so the read fails: that is light.
        let light = Fake::new(vec![None]);
        assert!(!appearance(&light).await);
        // Anything else the key might print still reads as light.
        assert!(!parse_appearance(Some("Light\n")));
        assert!(!parse_appearance(Some("")));
    }
}

#[cfg(test)]
mod bundle_tests {
    use super::*;
    #[test]
    fn bundle_ids_are_plain_identifiers() {
        assert!(valid_bundle_id("com.apple.calculator"));
        assert!(valid_bundle_id("net.shinyfrog.bear_2"));
        for bad in [
            "", "-a", "--help", "com.x y", "com/x", "..", ".hidden", "a;b",
        ] {
            assert!(!valid_bundle_id(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod screen_tests {
    use super::*;

    /// A press runs exactly one command, pinned per mode; nothing else may ever be built.
    #[tokio::test]
    async fn screen_runs_the_exact_command_per_mode_and_defaults_to_lock() {
        for (settings, expected) in [
            (json!({}), &LOCK_SCREEN),
            (json!({"mode": null}), &LOCK_SCREEN),
            (json!({"mode": "lock"}), &LOCK_SCREEN),
            (json!({"mode": "sleep-display"}), &SLEEP_DISPLAY),
        ] {
            let mut ran: Vec<(String, Vec<String>)> = vec![];
            execute_screen_with(&settings, |program, args| {
                ran.push((program.into(), args.iter().map(|a| a.to_string()).collect()));
                async { Ok(()) }
            })
            .await
            .unwrap();
            assert_eq!(
                ran.len(),
                1,
                "one press runs exactly one command: {settings}"
            );
            assert_eq!(ran[0].0, expected.program, "{settings}");
            assert_eq!(ran[0].1, expected.args, "{settings}");
        }
    }

    /// Any other mode value does nothing and returns an error; the runner is never reached.
    #[tokio::test]
    async fn an_unknown_mode_runs_nothing_and_errors() {
        for bad in [
            json!({"mode": "shutdown"}),
            json!({"mode": "restart"}),
            json!({"mode": "logout"}),
            json!({"mode": ""}),
            json!({"mode": 3}),
        ] {
            let mut ran = false;
            let error = execute_screen_with(&bad, |_, _| {
                ran = true;
                async { Ok(()) }
            })
            .await
            .unwrap_err();
            assert!(!ran, "nothing may run for {bad}");
            assert!(
                error.to_string().contains("lock or sleep-display"),
                "{bad}: {error}"
            );
        }
    }

    /// No mode ever shuts down, restarts or logs out: the runnable set is exactly the two pinned
    /// commands, and both only lock or sleep the display.
    #[test]
    fn no_mode_ever_shuts_down_restarts_or_logs_out() {
        assert_eq!(ScreenCommand::parse(&json!({})).unwrap(), LOCK_SCREEN);
        assert_eq!(
            ScreenCommand::parse(&json!({"mode": "lock"})).unwrap(),
            LOCK_SCREEN
        );
        assert_eq!(
            ScreenCommand::parse(&json!({"mode": "sleep-display"})).unwrap(),
            SLEEP_DISPLAY
        );
        for forbidden in [
            "shutdown",
            "restart",
            "reboot",
            "logout",
            "logOut",
            "terminate",
        ] {
            assert!(ScreenCommand::parse(&json!({"mode": forbidden})).is_err());
            for command in [&LOCK_SCREEN, &SLEEP_DISPLAY] {
                let text = format!("{} {:?}", command.program, command.args);
                assert!(
                    !text.contains(forbidden),
                    "{command:?} must never {forbidden}"
                );
            }
        }
    }

    /// No confirmation is asked: the command runs directly, exactly once per press.
    #[tokio::test]
    async fn a_screen_press_runs_the_command_directly_with_no_confirmation() {
        let mut calls = 0;
        execute_screen_with(&json!({"mode": "sleep-display"}), |program, args| {
            calls += 1;
            assert_eq!(program, SLEEP_DISPLAY.program);
            assert_eq!(args, SLEEP_DISPLAY.args);
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(calls, 1, "the command runs immediately, once");
    }

    /// The built-in declaration: a Keypad action, no Accessibility needed.
    #[test]
    fn every_builtin_declares_its_form_and_icon() {
        for id in crate::builtins::all().map(|b| b.id) {
            let declared = DECLARED
                .get(id)
                .unwrap_or_else(|| panic!("{id} has no declaration"));
            assert!(declared["icon"].is_string(), "{id}");
        }
        let listed = info();
        let action = |id: &str| {
            listed["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["uuid"] == format!("{PLUGIN_ID}.{id}"))
                .unwrap()
                .clone()
        };
        // Volume and brightness have nothing to set up: the key is the control (`slot.level`).
        for id in ["volume", "brightness", "cpu"] {
            assert_eq!(action(id)["duodeck"]["settings"], json!([]), "{id}");
        }
        let hotkey = action("hotkey");
        assert_eq!(hotkey["duodeck"]["settings"][1]["multiple"], true);
        assert_eq!(
            hotkey["duodeck"]["settings"][0]["options"]
                .as_array()
                .unwrap()
                .len(),
            HOTKEY_KEYS.len()
        );
        assert!(action("cpu")["duodeck"].get("live").is_none());
    }
    #[test]
    fn the_hotkey_form_uses_this_computers_key_names() {
        let values = |options: Value| -> Vec<String> {
            options
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["value"].as_str().unwrap().to_owned())
                .collect()
        };
        let modifiers = values(modifier_options());
        assert_eq!(modifiers.contains(&"windows".to_owned()), cfg!(windows));
        assert_eq!(modifiers.contains(&"control".to_owned()), !cfg!(windows));
        assert_eq!(
            key_label("Return"),
            if cfg!(windows) { "Enter" } else { "Return" }
        );
        assert_eq!(key_label("A"), "A");
    }
    #[test]
    fn screen_is_a_keypad_builtin() {
        let action = "com.duodeck.computer.screen";
        assert!(is_action(action));
        assert_eq!(controllers(action), &["Keypad"]);
        assert!(is_sensitive("screen") && !is_sensitive("open-link"));
        let info = info();
        let listed = info["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == action)
            .unwrap();
        assert_eq!(listed["name"], "Lock or sleep screen");
        assert_eq!(listed["controllers"], json!(["Keypad"]));
        assert_eq!(listed["requiresAccessibility"], false);
        // Locking or sleeping ends the session: the phone confirms it first. Ordinary keys carry no such flag.
        assert_eq!(listed["sensitive"], true);
        for plain in ["open-link", "hotkey", "volume", "appearance"] {
            let entry = info["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["uuid"] == format!("{PLUGIN_ID}.{plain}"))
                .unwrap();
            assert_eq!(entry["sensitive"], false, "{plain}");
        }
    }
}

#[cfg(test)]
mod windows_app_tests {
    use super::windows_app_path;

    fn var(name: &str) -> Option<String> {
        match name {
            "ProgramFiles" => Some("C:\\Program Files".into()),
            "Evil" => Some("\\\\server\\share".into()),
            "Pct" => Some("a%b".into()),
            _ => None,
        }
    }

    #[test]
    fn programs_and_shortcuts_on_a_local_drive_start() {
        for (raw, want) in [
            ("C:\\Tools\\a.exe", "C:\\Tools\\a.exe"),
            ("d:/Tools/A.EXE", "d:/Tools/A.EXE"),
            (
                "C:\\Users\\me\\Desktop\\Game.lnk",
                "C:\\Users\\me\\Desktop\\Game.lnk",
            ),
            (
                "%ProgramFiles%\\Tool\\t.exe",
                "C:\\Program Files\\Tool\\t.exe",
            ),
        ] {
            assert_eq!(windows_app_path(raw, var).unwrap(), want, "{raw}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "\\\\server\\share\\a.exe",
            "//server/share/a.exe",
            "%Evil%\\a.exe",
            "\\\\?\\C:\\a.exe",
            "a.exe",
            "\\Windows\\a.exe",
            "C:a.exe",
            "C:\\x\\..\\a.exe",
            "C:\\a.exe -h",
            "C:\\a.exe /c calc",
            "C:\\a.bat",
            "C:\\doc.pdf",
            "C:\\a.exe:stream.exe",
            "C:\\a\"b.exe",
            "C:\\a.exe | calc.exe",
            "%Missing%\\a.exe",
            "%Pct%\\a.exe",
            "%ProgramFiles\\a.exe",
            "cmd /c start a.exe",
            "",
        ] {
            assert!(windows_app_path(bad, var).is_err(), "{bad}");
        }
    }
}
