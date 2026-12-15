//! Computer actions use fixed programs and argument arrays, never a shell.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, process::Command};
pub const PLUGIN_ID: &str = "com.duodeck.computer";
const ACTIONS: [(&str, &str); 16] = [
    ("open-link", "Open link"),
    ("open-app", "Open app"),
    ("shortcut", "Run Apple Shortcut"),
    ("paste", "Paste text"),
    ("hotkey", "Hotkey"),
    ("media", "Media"),
    ("screen", "Lock or sleep screen"),
    ("volume", "System volume"),
    ("brightness", "Screen brightness"),
    ("scrub", "Media scrub"),
    ("cpu", "CPU"),
    ("memory", "Memory"),
    ("disk", "Disk"),
    ("battery", "Battery"),
    ("network", "Network"),
    ("now-playing", "Now playing"),
];
/// Dial-only built-ins (`knobs.rs`); every other built-in is a key.
fn is_dial(id: &str) -> bool {
    matches!(id, "volume" | "brightness" | "scrub")
}
/// The controllers a built-in action can sit on.
pub fn controllers(action: &str) -> &'static [&'static str] {
    match action.strip_prefix(&format!("{PLUGIN_ID}.")) {
        Some(id) if is_dial(id) => &["Encoder"],
        _ => &["Keypad"],
    }
}
pub fn is_action(action: &str) -> bool {
    ACTIONS
        .iter()
        .any(|(id, _)| action == format!("{PLUGIN_ID}.{id}"))
}
pub fn info() -> Value {
    json!({"id":PLUGIN_ID,"name":"Computer","icon":null,"version":env!("CARGO_PKG_VERSION"),"builtin":true,"actions":ACTIONS.iter().map(|(id,name)| json!({"uuid":format!("{PLUGIN_ID}.{id}"),"name":name,"icon":null,"keyImage":null,"controllers":controllers(&format!("{PLUGIN_ID}.{id}")),"available":cfg!(target_os="macos") && (*id != "brightness" || crate::knobs::has_builtin_display()),"requiresAccessibility":matches!(*id,"paste"|"hotkey"|"media")})).collect::<Vec<_>>()})
}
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
/// A launch-agent helper has no window, so without this the user would have to find the binary by hand.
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
        false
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
        false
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
fn key(key: u16, flags: u64) -> Result<()> {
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
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (key, flags);
        bail!("macOS required")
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
fn text<'a>(settings: &'a Value, field: &str) -> Result<&'a str> {
    settings[field]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .with_context(|| format!("{field} must be a nonempty string"))
}
async fn run(program: &str, args: &[&str]) -> Result<()> {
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
/// The exact fixed command the `screen` built-in runs (program and argument array, never a shell);
/// the unit tests pin both as the fake runner. A missing or null `mode` defaults to lock, as `media`
/// defaults to `playPause`; any other value only errors, so a wrong mode can never shut down, restart
/// or log out. Lock switches to the login window with the binary the menu bar's user menu runs (no
/// Accessibility permission involved); sleep-display is `pmset displaysleepnow`. Both only affect
/// the user's own Mac, so the key asks for no confirmation.
fn screen_command(settings: &Value) -> Result<(&'static str, &'static [&'static str])> {
    let mode = match settings.get("mode") {
        None | Some(Value::Null) => None,
        Some(mode) => Some(
            mode.as_str()
                .context("screen mode must be lock or sleep-display")?,
        ),
    };
    match mode {
        None | Some("lock") => Ok((
            "/System/Library/CoreServices/Menu Extras/user.menu/Contents/Resources/CGSession",
            &["-suspend"],
        )),
        Some("sleep-display") => Ok(("/usr/bin/pmset", &["displaysleepnow"])),
        Some(other) => bail!("screen mode must be lock or sleep-display, not {other:?}"),
    }
}
pub async fn execute(action: &str, settings: &Value) -> Result<()> {
    execute_with_accessibility(action, settings, accessibility()).await
}
async fn execute_with_accessibility(action: &str, settings: &Value, trusted: bool) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("computer actions require macOS");
    }
    let kind = action
        .strip_prefix(&format!("{PLUGIN_ID}."))
        .context("unknown built-in action")?;
    if matches!(kind, "paste" | "hotkey" | "media") && !trusted {
        bail!(
            "macOS Accessibility permission required; enable DuoDeck in System Settings > Privacy & Security > Accessibility"
        );
    }
    match kind {
        "open-link" => {
            let url = text(settings, "url")?;
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                bail!("url must use http(s)");
            }
            run("/usr/bin/open", &["--", url]).await
        }
        "open-app" => {
            // `bundleId` (from engine.apps) is the stable choice; `app` (a name or path) still works.
            if let Some(id) = settings["bundleId"].as_str().filter(|s| !s.is_empty()) {
                if !valid_bundle_id(id) {
                    bail!("bundleId must look like com.example.App");
                }
                run("/usr/bin/open", &["-b", id]).await
            } else {
                run("/usr/bin/open", &["-a", text(settings, "app")?]).await
            }
        }
        "shortcut" => {
            run(
                "/usr/bin/shortcuts",
                &["run", "--", text(settings, "name")?],
            )
            .await
        }
        "paste" => {
            let value = settings["text"].as_str().context("text must be a string")?;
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
            key(9, 1 << 20)
        }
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
                        _ => bail!("unknown modifier"),
                    };
                }
            }
            key(code as u16, flags)
        }
        "volume" | "brightness" | "scrub" => bail!("dial actions run from a dial"),
        "media" => {
            let code = match text(settings, "command")? {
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
        "screen" => {
            let (program, args) = screen_command(settings)?;
            run(program, args).await
        }
        // The live value is sampled by `tiles`; the key itself does nothing.
        "cpu" | "memory" | "disk" | "battery" | "network" => Ok(()),
        "now-playing" => crate::tiles::play_pause().await,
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
            let error =
                execute_with_accessibility(&format!("{PLUGIN_ID}.{kind}"), &settings, false)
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
    const LOCK: (&str, &[&str]) = (
        "/System/Library/CoreServices/Menu Extras/user.menu/Contents/Resources/CGSession",
        &["-suspend"],
    );
    const SLEEP: (&str, &[&str]) = ("/usr/bin/pmset", &["displaysleepnow"]);

    /// The fake runner: the exact fixed command each `screen` mode runs, pinned. Neither can shut
    /// down, restart or log out, and neither asks for a confirmation.
    #[test]
    fn the_exact_command_per_screen_mode() {
        assert_eq!(
            screen_command(&json!({})).unwrap(),
            LOCK,
            "no mode defaults to lock"
        );
        assert_eq!(screen_command(&json!({"mode":null})).unwrap(), LOCK);
        assert_eq!(screen_command(&json!({"mode":"lock"})).unwrap(), LOCK);
        assert_eq!(
            screen_command(&json!({"mode":"sleep-display"})).unwrap(),
            SLEEP
        );
    }

    /// Any other mode (or a non-string one) does nothing and returns an error, never a command.
    #[test]
    fn any_other_screen_mode_only_errors() {
        for settings in [
            json!({"mode":"shut-down"}),
            json!({"mode":"shutdown"}),
            json!({"mode":"restart"}),
            json!({"mode":"logout"}),
            json!({"mode":"sleep"}),
            json!({"mode":"lock screen"}),
            json!({"mode":""}),
            json!({"mode":5}),
        ] {
            assert!(
                screen_command(&settings).is_err(),
                "mode {:?} must be refused",
                settings["mode"]
            );
        }
    }

    /// The descriptor: a Keypad built-in that needs no Accessibility and exists only on macOS.
    #[test]
    fn screen_is_an_unconditional_macos_keypad_builtin() {
        assert!(is_action("com.duodeck.computer.screen"));
        assert_eq!(controllers("com.duodeck.computer.screen"), &["Keypad"]);
        let screen = info()["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == "com.duodeck.computer.screen")
            .unwrap()
            .clone();
        assert_eq!(screen["controllers"], json!(["Keypad"]));
        assert_eq!(screen["requiresAccessibility"], false);
        assert_eq!(screen["available"], cfg!(target_os = "macos"));
    }
}
