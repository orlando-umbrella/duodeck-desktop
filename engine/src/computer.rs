//! Computer actions use fixed programs and argument arrays, never a shell.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};
use tokio::{io::AsyncWriteExt, process::Command};
pub const PLUGIN_ID: &str = "com.duodeck.computer";
const ACTIONS: [(&str, &str); 16] = [
    ("open-link", "Open link"),
    ("open-app", "Open app"),
    ("shortcut", "Run Apple Shortcut"),
    ("paste", "Paste text"),
    ("hotkey", "Hotkey"),
    ("media", "Media"),
    ("volume", "System volume"),
    ("brightness", "Screen brightness"),
    ("scrub", "Media scrub"),
    ("cpu", "CPU"),
    ("memory", "Memory"),
    ("disk", "Disk"),
    ("battery", "Battery"),
    ("network", "Network"),
    ("now-playing", "Now playing"),
    ("appearance", "Appearance"),
];
/// Dial-and-key built-ins (`knobs.rs`); every other built-in is a key.
fn is_dial(id: &str) -> bool {
    matches!(id, "volume" | "brightness" | "scrub")
}
/// The controllers a built-in action can sit on.
pub fn controllers(action: &str) -> &'static [&'static str] {
    match action.strip_prefix(&format!("{PLUGIN_ID}.")) {
        // The volume action also runs as keys: mute, up and down (its `mode` setting).
        Some("volume") => &["Encoder", "Keypad"],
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
    if !cfg!(target_os = "macos") {
        bail!("computer actions require macOS");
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
const APPEARANCE_TOGGLE: (&str, &[&str]) = (
    "/usr/bin/osascript",
    &[
        "-e",
        "tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode",
    ],
);
/// `defaults read -g AppleInterfaceStyle` prints `Dark` in dark mode; a light Mac has no such key at
/// all, so a failed read means light.
const APPEARANCE_STYLE: (&str, &[&str]) =
    ("/usr/bin/defaults", &["read", "-g", "AppleInterfaceStyle"]);

/// What one runner command returned: the program's output, or `None` when it failed or timed out.
pub(crate) type Output = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Where the appearance commands run: the real [`System`] spawns a fixed program with an argument
/// array (no shell); tests record the argv and answer from a script of outputs.
pub(crate) trait Runner: Send + Sync {
    fn capture(&self, program: &str, args: &[&str]) -> Output;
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
pub fn parse_appearance(output: Option<&str>) -> bool {
    output.is_some_and(|out| out.trim() == "Dark")
}

/// Reads the current appearance through `runner`.
pub async fn appearance(runner: &dyn Runner) -> bool {
    parse_appearance(
        runner
            .capture(APPEARANCE_STYLE.0, APPEARANCE_STYLE.1)
            .await
            .as_deref(),
    )
}

pub async fn execute(action: &str, settings: &Value) -> Result<()> {
    execute_for(action, settings, accessibility(), &System).await
}
/// `trusted` is the sampled macOS Accessibility state; `runner` is where the appearance commands run
/// (the real [`System`] process spawn, or a fake in tests).
async fn execute_for(
    action: &str,
    settings: &Value,
    trusted: bool,
    runner: &dyn Runner,
) -> Result<()> {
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
        "volume" => {
            let mode = crate::knobs::volume_mode(settings)?;
            crate::knobs::press_volume(mode, crate::knobs::core_audio()).await
        }
        "brightness" | "scrub" => bail!("dial actions run from a dial"),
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
        // The live value is sampled by `tiles`; the key itself does nothing.
        "cpu" | "memory" | "disk" | "battery" | "network" => Ok(()),
        "now-playing" => crate::tiles::play_pause().await,
        "appearance" => match runner
            .capture(APPEARANCE_TOGGLE.0, APPEARANCE_TOGGLE.1)
            .await
        {
            Some(_) => Ok(()),
            None => bail!("toggling the appearance failed (Automation permission?)"),
        },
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
