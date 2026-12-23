//! Pointer and keyboard injection for the Duo showcase profiles (trackpad and keyboard).
//!
//! Hot path: the phone socket loop parses a pointer frame into a small `Copy` event and pushes it to
//! one worker thread (no host lock, no JSON `Value`). The worker coalesces consecutive moves and
//! scrolls into one CGEvent, so a burst of touch samples never builds a queue. Engine-side latency
//! target is under 10 ms from frame receipt to `CGEventPost`; `stats()` reports it.
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

/// Engine-side budget from frame receipt to the OS event being posted.
pub const LATENCY_TARGET: Duration = Duration::from_millis(10);
const MAX_TEXT_CHARS: usize = 4096;
const MAX_COMBO_KEYS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Move {
        dx: f64,
        dy: f64,
    },
    Button {
        button: Button,
        down: bool,
    },
    Scroll {
        dx: f64,
        dy: f64,
    },
    Text(String),
    Combo(Combo),
    /// The modifiers held down now (the whole set; empty releases them all).
    Modifiers(u64),
    System(SystemKey),
}

/// Keys that are not keyboard keys to macOS: brightness, volume and media. Posted as system-defined events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemKey {
    VolumeUp,
    VolumeDown,
    Mute,
    BrightnessUp,
    BrightnessDown,
    PlayPause,
    Next,
    Previous,
}
impl SystemKey {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_lowercase().as_str() {
            "volumeup" => Self::VolumeUp,
            "volumedown" => Self::VolumeDown,
            "mute" => Self::Mute,
            "brightnessup" => Self::BrightnessUp,
            "brightnessdown" => Self::BrightnessDown,
            "playpause" => Self::PlayPause,
            "next" => Self::Next,
            "previous" => Self::Previous,
            _ => return None,
        })
    }
    /// The name on the wire, which the file sink logs.
    pub fn name(self) -> &'static str {
        match self {
            Self::VolumeUp => "volumeup",
            Self::VolumeDown => "volumedown",
            Self::Mute => "mute",
            Self::BrightnessUp => "brightnessup",
            Self::BrightnessDown => "brightnessdown",
            Self::PlayPause => "playpause",
            Self::Next => "next",
            Self::Previous => "previous",
        }
    }
    /// IOKit's NX_KEYTYPE_* number for this key.
    #[cfg(target_os = "macos")]
    fn nx(self) -> i64 {
        match self {
            Self::VolumeUp => 0,
            Self::VolumeDown => 1,
            Self::BrightnessUp => 2,
            Self::BrightnessDown => 3,
            Self::Mute => 7,
            Self::PlayPause => 16,
            Self::Next => 17,
            Self::Previous => 18,
        }
    }
}

/// Modifier flags plus one non-modifier key (macOS virtual key code).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combo {
    pub flags: u64,
    pub key: u16,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Keys {
    List(Vec<String>),
    One(String),
}
#[derive(Deserialize)]
#[serde(tag = "type", content = "data")]
enum Wire {
    #[serde(rename = "pointer.move")]
    Move { dx: f64, dy: f64 },
    #[serde(rename = "pointer.scroll")]
    Scroll { dx: f64, dy: f64 },
    #[serde(rename = "pointer.button")]
    Button { button: Button, down: bool },
    #[serde(rename = "key.text")]
    Text { text: String },
    #[serde(rename = "key.combo")]
    Combo { keys: Keys },
    #[serde(rename = "key.modifiers")]
    Modifiers { keys: Vec<String> },
    #[serde(rename = "key.system")]
    System { key: String },
}

/// Cheap pre-check so ordinary frames never pay for a typed parse attempt.
pub fn looks_like_input(frame: &str) -> bool {
    frame.contains("\"pointer.")
        || frame.contains("\"key.text\"")
        || frame.contains("\"key.combo\"")
        || frame.contains("\"key.modifiers\"")
        || frame.contains("\"key.system\"")
}

/// Parses a raw phone frame. `None` when it is not an input event; `Some(Err)` when it is one but invalid.
pub fn parse_frame(frame: &str) -> Option<Result<Event>> {
    if !looks_like_input(frame) {
        return None;
    }
    let wire = match serde_json::from_str::<Wire>(frame) {
        Ok(wire) => wire,
        Err(e) => {
            // `type` may be some other message that merely mentions pointer.* in a string.
            return serde_json::from_str::<Value>(frame)
                .ok()
                .and_then(|v| v["type"].as_str().map(str::to_owned))
                .filter(|t| t.starts_with("pointer.") || t.starts_with("key."))
                .map(|_| Err(anyhow::anyhow!("invalid input event: {e}")));
        }
    };
    Some(match wire {
        Wire::Move { dx, dy } => finite(dx, dy).map(|_| Event::Move { dx, dy }),
        Wire::Scroll { dx, dy } => finite(dx, dy).map(|_| Event::Scroll { dx, dy }),
        Wire::Button { button, down } => Ok(Event::Button { button, down }),
        Wire::Text { text } => {
            if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS || text.contains('\0') {
                Err(anyhow::anyhow!(
                    "text must be 1..{MAX_TEXT_CHARS} characters"
                ))
            } else {
                Ok(Event::Text(text))
            }
        }
        Wire::Combo { keys } => parse_combo(keys).map(Event::Combo),
        Wire::Modifiers { keys } => parse_modifiers(&keys).map(Event::Modifiers),
        Wire::System { key } => SystemKey::parse(&key)
            .map(Event::System)
            .ok_or_else(|| anyhow::anyhow!("unknown system key: {key}")),
    })
}
fn finite(dx: f64, dy: f64) -> Result<()> {
    if !dx.is_finite() || !dy.is_finite() || dx.abs() > 10_000.0 || dy.abs() > 10_000.0 {
        bail!("dx and dy must be finite numbers within 10000");
    }
    Ok(())
}

/// The Windows key. Not a macOS modifier, so no macOS flag bit means it; Windows only (`modifier_flag`).
#[cfg(windows)]
const WIN: u64 = 1 << 40;
const CMD: u64 = 1 << 20;
const SHIFT: u64 = 1 << 17;
const OPTION: u64 = 1 << 19;
const CONTROL: u64 = 1 << 18;
const FN: u64 = 1 << 23;

/// The flag for a modifier name, `None` for anything else.
fn modifier_flag(name: &str) -> Option<u64> {
    Some(match name.trim().to_lowercase().as_str() {
        #[cfg(windows)]
        "win" | "windows" | "meta" | "super" => WIN,
        "cmd" | "command" => CMD,
        #[cfg(not(windows))]
        "meta" | "super" => CMD,
        "shift" => SHIFT,
        "alt" | "option" | "opt" => OPTION,
        "ctrl" | "control" => CONTROL,
        "fn" => FN,
        _ => return None,
    })
}

fn parse_modifiers(keys: &[String]) -> Result<u64> {
    if keys.len() > MAX_COMBO_KEYS {
        bail!("at most {MAX_COMBO_KEYS} modifiers");
    }
    keys.iter().try_fold(0, |flags, name| {
        modifier_flag(name)
            .map(|flag| flags | flag)
            .ok_or_else(|| anyhow::anyhow!("not a modifier: {name}"))
    })
}

fn parse_combo(keys: Keys) -> Result<Combo> {
    let names: Vec<String> = match keys {
        Keys::List(list) => list,
        Keys::One(one) => one.split('+').map(str::to_owned).collect(),
    };
    if names.is_empty() || names.len() > MAX_COMBO_KEYS {
        bail!("keys must name 1..{MAX_COMBO_KEYS} keys");
    }
    let (mut flags, mut key) = (0, None);
    for name in &names {
        let name = name.trim().to_lowercase();
        match modifier_flag(&name) {
            Some(flag) => flags |= flag,
            None => {
                let code = keycode(&name).ok_or_else(|| anyhow::anyhow!("unknown key: {name}"))?;
                if key.replace(code).is_some() {
                    bail!("a combo has one non-modifier key");
                }
            }
        }
    }
    Ok(Combo {
        flags,
        key: key.ok_or_else(|| anyhow::anyhow!("a combo needs a non-modifier key"))?,
    })
}

/// macOS virtual key codes (ANSI layout; the code is the physical key, not the character).
pub fn keycode(name: &str) -> Option<u16> {
    Some(match name {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "=" | "equals" => 24,
        "9" => 25,
        "7" => 26,
        "-" | "minus" => 27,
        "8" => 28,
        "0" => 29,
        "]" => 30,
        "o" => 31,
        "u" => 32,
        "[" => 33,
        "i" => 34,
        "p" => 35,
        "return" | "enter" => 36,
        "l" => 37,
        "j" => 38,
        "'" | "quote" => 39,
        "k" => 40,
        ";" | "semicolon" => 41,
        "\\" | "backslash" => 42,
        "," | "comma" => 43,
        "/" | "slash" => 44,
        "n" => 45,
        "m" => 46,
        "." | "period" => 47,
        "tab" => 48,
        "space" | " " => 49,
        "`" | "grave" => 50,
        "delete" | "backspace" => 51,
        "escape" | "esc" => 53,
        "forwarddelete" => 117,
        "home" => 115,
        "end" => 119,
        "pageup" => 116,
        "pagedown" => 121,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "f1" => 122,
        "f2" => 120,
        "f3" => 99,
        "f4" => 118,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f8" => 100,
        "f9" => 101,
        "f10" => 109,
        "f11" => 103,
        "f12" => 111,
        "f13" => 105,
        "f14" => 107,
        "f15" => 113,
        "f16" => 106,
        "f17" => 64,
        "f18" => 79,
        "f19" => 80,
        "f20" => 90,
        _ => return None,
    })
}

/// What actually produces the OS events. A trait so the coalescing and ordering logic is tested
/// without moving the real cursor.
pub trait Poster {
    /// One-off setup so the first real event is as fast as the rest.
    fn warm(&mut self) {}
    fn trusted(&mut self) -> bool;
    fn move_by(&mut self, dx: f64, dy: f64) -> Result<()>;
    fn button(&mut self, button: Button, down: bool) -> Result<()>;
    fn scroll(&mut self, dx: f64, dy: f64) -> Result<()>;
    fn text(&mut self, text: &str) -> Result<()>;
    /// A combo's own modifiers plus the ones held down by `key.modifiers`.
    fn combo(&mut self, combo: Combo) -> Result<()>;
    /// Presses and releases the modifier keys so the computer holds exactly `flags`; mouse, scroll and combo events carry them.
    fn modifiers(&mut self, flags: u64) -> Result<()>;
    fn system(&mut self, key: SystemKey) -> Result<()>;
}

/// Adds consecutive moves and consecutive scrolls into one event; any other event keeps its place.
pub fn coalesce(events: Vec<Event>) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    for event in events {
        match (out.last_mut(), &event) {
            (Some(Event::Move { dx, dy }), Event::Move { dx: x, dy: y })
            | (Some(Event::Scroll { dx, dy }), Event::Scroll { dx: x, dy: y }) => {
                *dx += x;
                *dy += y;
            }
            _ => out.push(event),
        }
    }
    out
}

pub fn apply(poster: &mut dyn Poster, event: &Event) -> Result<()> {
    match event {
        Event::Move { dx, dy } => poster.move_by(*dx, *dy),
        Event::Button { button, down } => poster.button(*button, *down),
        Event::Scroll { dx, dy } => poster.scroll(*dx, *dy),
        Event::Text(text) => poster.text(text),
        Event::Combo(combo) => poster.combo(*combo),
        Event::Modifiers(flags) => poster.modifiers(*flags),
        Event::System(key) => poster.system(*key),
    }
}

static EVENTS: AtomicU64 = AtomicU64::new(0);
static SUM_US: AtomicU64 = AtomicU64::new(0);
static MAX_US: AtomicU64 = AtomicU64::new(0);
static OVER_TARGET: AtomicU64 = AtomicU64::new(0);
static COALESCED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
/// Cached by the worker; `submit` reads it without a syscall.
static TRUSTED: AtomicBool = AtomicBool::new(true);

pub fn stats() -> Value {
    let events = EVENTS.load(Ordering::Relaxed);
    json!({
        "events": events,
        "coalesced": COALESCED.load(Ordering::Relaxed),
        "failed": FAILED.load(Ordering::Relaxed),
        "meanUs": SUM_US.load(Ordering::Relaxed).checked_div(events).unwrap_or(0),
        "maxUs": MAX_US.load(Ordering::Relaxed),
        "overTarget": OVER_TARGET.load(Ordering::Relaxed),
        "targetUs": LATENCY_TARGET.as_micros() as u64,
        "accessibility": TRUSTED.load(Ordering::Relaxed),
    })
}
fn record(latency: Duration) {
    let us = latency.as_micros() as u64;
    EVENTS.fetch_add(1, Ordering::Relaxed);
    SUM_US.fetch_add(us, Ordering::Relaxed);
    MAX_US.fetch_max(us, Ordering::Relaxed);
    if latency > LATENCY_TARGET {
        OVER_TARGET.fetch_add(1, Ordering::Relaxed);
    }
}

struct Queued {
    event: Event,
    at: Instant,
}
pub enum Submitted {
    Queued,
    /// The worker found macOS Accessibility not granted; the event was not posted.
    AccessibilityRequired,
}

static QUEUE: OnceLock<Sender<Queued>> = OnceLock::new();
/// `DUODECK_INPUT_SINK=<file>` logs resolved events as JSON lines instead of posting them: the e2e
/// scripts use it so a test never moves the user's real cursor.
fn make_poster() -> Box<dyn Poster + Send> {
    if let Some(path) = std::env::var_os("DUODECK_INPUT_SINK").filter(|p| !p.is_empty()) {
        return Box::new(sink::FilePoster::new(path.into()));
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::MacPoster::new())
    }
    #[cfg(windows)]
    {
        Box::new(win::WinPoster::new())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Box::new(sink::Unsupported)
    }
}
fn queue() -> &'static Sender<Queued> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("duodeck-input".into())
            .spawn(move || worker(rx, make_poster()))
            .expect("input worker");
        tx
    })
}
/// Starts the worker at engine startup (Accessibility check, display list, event source) so the first
/// touch is not the slow one. The checks run on the worker thread, never on the socket loop.
pub fn warm() {
    queue();
}
pub fn submit(event: Event) -> Submitted {
    let queue = queue();
    let refused = !TRUSTED.load(Ordering::Relaxed);
    let _ = queue.send(Queued {
        event,
        at: Instant::now(),
    });
    if refused {
        Submitted::AccessibilityRequired
    } else {
        Submitted::Queued
    }
}

/// The modifiers the worker believes are held (what `key.modifiers` last set), for `release_modifiers`.
static HELD: AtomicU64 = AtomicU64::new(0);
/// A held modifier is let go after this long without any input: a phone that vanished must not leave Command down.
const HOLD_LIMIT: Duration = Duration::from_secs(60);

pub fn modifiers_held() -> bool {
    HELD.load(Ordering::Relaxed) != 0
}
/// Lets go of every held modifier (the phone that held them disconnected).
pub fn release_modifiers() {
    if HELD.load(Ordering::Relaxed) != 0 {
        submit(Event::Modifiers(0));
    }
}

fn worker(rx: Receiver<Queued>, mut poster: Box<dyn Poster + Send>) {
    poster.warm();
    TRUSTED.store(poster.trusted(), Ordering::Relaxed);
    let mut last_input = Instant::now();
    loop {
        let first = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(first) => first,
            Err(RecvTimeoutError::Timeout) => {
                // A permission granted while nobody touched the pad: the next touch must not be refused.
                TRUSTED.store(poster.trusted(), Ordering::Relaxed);
                if HELD.load(Ordering::Relaxed) != 0 && last_input.elapsed() > HOLD_LIMIT {
                    let _ = poster.modifiers(0);
                    HELD.store(0, Ordering::Relaxed);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        last_input = Instant::now();
        let oldest = first.at;
        let mut events = vec![first.event];
        while let Ok(next) = rx.try_recv() {
            events.push(next.event);
        }
        let before = events.len();
        let events = coalesce(events);
        COALESCED.fetch_add((before - events.len()) as u64, Ordering::Relaxed);
        let trusted = poster.trusted();
        TRUSTED.store(trusted, Ordering::Relaxed);
        for event in &events {
            if trusted && apply(poster.as_mut(), event).is_err() {
                FAILED.fetch_add(1, Ordering::Relaxed);
            }
            if let Event::Modifiers(flags) = event {
                HELD.store(*flags, Ordering::Relaxed);
            }
            // Latency is measured from the oldest frame in this batch, so queueing counts.
            record(oldest.elapsed());
        }
    }
}

#[cfg(windows)]
#[path = "input_win.rs"]
mod win;
#[cfg(any(windows, test))]
#[path = "input_winkeys.rs"]
mod winkeys;
#[cfg(windows)]
pub use win::{clear_clipboard, key_state, set_clipboard, tap, tap_system};

mod sink {
    use super::*;
    use std::{io::Write, path::PathBuf};
    pub struct FilePoster(PathBuf, u64);
    impl FilePoster {
        pub fn new(path: PathBuf) -> Self {
            Self(path, 0)
        }
        fn line(&mut self, value: Value) -> Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&self.0)?;
            writeln!(file, "{value}")?;
            Ok(())
        }
    }
    impl Poster for FilePoster {
        fn trusted(&mut self) -> bool {
            true
        }
        fn move_by(&mut self, dx: f64, dy: f64) -> Result<()> {
            self.line(json!({"kind":"move","dx":dx,"dy":dy}))
        }
        fn button(&mut self, button: Button, down: bool) -> Result<()> {
            let flags = self.1;
            self.line(
                json!({"kind":"button","button":format!("{button:?}").to_lowercase(),"down":down,"flags":flags}),
            )
        }
        fn scroll(&mut self, dx: f64, dy: f64) -> Result<()> {
            self.line(json!({"kind":"scroll","dx":dx,"dy":dy}))
        }
        fn text(&mut self, text: &str) -> Result<()> {
            self.line(json!({"kind":"text","text":text}))
        }
        fn combo(&mut self, combo: Combo) -> Result<()> {
            self.line(json!({"kind":"combo","flags":combo.flags | self.1,"key":combo.key}))
        }
        fn modifiers(&mut self, flags: u64) -> Result<()> {
            self.1 = flags;
            self.line(json!({"kind":"modifiers","flags":flags}))
        }
        fn system(&mut self, key: SystemKey) -> Result<()> {
            self.line(json!({"kind":"system","key":key.name()}))
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    pub struct Unsupported;
    #[cfg(not(any(target_os = "macos", windows)))]
    impl Poster for Unsupported {
        fn trusted(&mut self) -> bool {
            false
        }
        fn move_by(&mut self, _: f64, _: f64) -> Result<()> {
            bail!("macOS required")
        }
        fn button(&mut self, _: Button, _: bool) -> Result<()> {
            bail!("macOS required")
        }
        fn scroll(&mut self, _: f64, _: f64) -> Result<()> {
            bail!("macOS required")
        }
        fn text(&mut self, _: &str) -> Result<()> {
            bail!("macOS required")
        }
        fn combo(&mut self, _: Combo) -> Result<()> {
            bail!("macOS required")
        }
        fn modifiers(&mut self, _: u64) -> Result<()> {
            bail!("macOS required")
        }
        fn system(&mut self, _: SystemKey) -> Result<()> {
            bail!("macOS required")
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Size {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        origin: Point,
        size: Size,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceCreate(state: i32) -> *mut c_void;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> Point;
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            kind: u32,
            at: Point,
            button: u32,
        ) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            w1: i32,
            w2: i32,
            w3: i32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(event: *mut c_void, len: usize, text: *const u16);
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventPost(tap: u32, event: *mut c_void);
        fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(id: u32) -> Rect;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
    }
    // Brightness, volume and media keys exist only as NSEvent system-defined events, so they go through AppKit.
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
    /// The modifier keys in the order they are pressed, with their virtual key codes.
    const MODIFIER_KEYS: [(u64, u16); 5] = [
        (CMD, 55),
        (SHIFT, 56),
        (OPTION, 58),
        (CONTROL, 59),
        (FN, 63),
    ];
    const SESSION_TAP: u32 = 1;
    const HID_TAP: u32 = 0;
    const MOUSE_MOVED: u32 = 5;
    const FIELD_CLICK_STATE: u32 = 1;
    const FIELD_DELTA_X: u32 = 4;
    const FIELD_DELTA_Y: u32 = 5;

    pub struct MacPoster {
        source: *mut c_void,
        held: [bool; 3],
        /// The modifiers held by `key.modifiers`; every mouse, scroll and combo event carries them.
        flags: u64,
        last_down: Option<(Instant, Button, Point, i64)>,
        trusted_at: Option<(Instant, bool)>,
        bounds: Option<(Instant, Rect)>,
    }
    // The CGEventSource is only used from the single worker thread.
    unsafe impl Send for MacPoster {}
    impl MacPoster {
        pub fn new() -> Self {
            Self {
                source: unsafe { CGEventSourceCreate(1) },
                held: [false; 3],
                flags: 0,
                last_down: None,
                trusted_at: None,
                bounds: None,
            }
        }
        fn location(&self) -> Point {
            unsafe {
                let probe = CGEventCreate(self.source);
                if probe.is_null() {
                    return Point::default();
                }
                let at = CGEventGetLocation(probe);
                CFRelease(probe);
                at
            }
        }
        /// Union of all active displays; refreshed every few seconds in case a monitor changes.
        fn desktop(&mut self) -> Rect {
            if let Some((at, rect)) = self.bounds
                && at.elapsed() < Duration::from_secs(5)
            {
                return rect;
            }
            let mut ids = [0u32; 16];
            let mut count = 0u32;
            let rect = unsafe {
                if CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) != 0 || count == 0 {
                    Rect {
                        origin: Point::default(),
                        size: Size { w: 1e6, h: 1e6 },
                    }
                } else {
                    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                    for id in &ids[..count as usize] {
                        let b = CGDisplayBounds(*id);
                        x0 = x0.min(b.origin.x);
                        y0 = y0.min(b.origin.y);
                        x1 = x1.max(b.origin.x + b.size.w);
                        y1 = y1.max(b.origin.y + b.size.h);
                    }
                    Rect {
                        origin: Point { x: x0, y: y0 },
                        size: Size {
                            w: x1 - x0,
                            h: y1 - y0,
                        },
                    }
                }
            };
            self.bounds = Some((Instant::now(), rect));
            rect
        }
        fn post(event: *mut c_void) -> Result<()> {
            if event.is_null() {
                bail!("could not create event");
            }
            unsafe {
                CGEventPost(HID_TAP, event);
                CFRelease(event);
            }
            Ok(())
        }
        fn key(&self, key: u16, down: bool, flags: u64, text: Option<&[u16]>) -> Result<()> {
            unsafe {
                let event = CGEventCreateKeyboardEvent(self.source, key, down);
                if event.is_null() {
                    bail!("could not create keyboard event");
                }
                CGEventSetFlags(event, flags);
                if let Some(text) = text {
                    CGEventKeyboardSetUnicodeString(event, text.len(), text.as_ptr());
                }
                Self::post(event)
            }
        }
    }
    impl Poster for MacPoster {
        fn warm(&mut self) {
            self.desktop();
            self.location();
        }
        fn trusted(&mut self) -> bool {
            // AXIsProcessTrusted is cheap, but once a second is plenty and keeps the path flat.
            if let Some((at, value)) = self.trusted_at
                && at.elapsed() < Duration::from_secs(1)
            {
                return value;
            }
            let value = crate::computer::accessibility();
            self.trusted_at = Some((Instant::now(), value));
            value
        }
        fn move_by(&mut self, dx: f64, dy: f64) -> Result<()> {
            let desktop = self.desktop();
            let here = self.location();
            let at = Point {
                x: (here.x + dx).clamp(desktop.origin.x, desktop.origin.x + desktop.size.w - 1.0),
                y: (here.y + dy).clamp(desktop.origin.y, desktop.origin.y + desktop.size.h - 1.0),
            };
            // Held button: apps expect drag events, not plain moves.
            let (kind, button) = if self.held[0] {
                (6, 0)
            } else if self.held[1] {
                (7, 1)
            } else if self.held[2] {
                (27, 2)
            } else {
                (MOUSE_MOVED, 0)
            };
            unsafe {
                let event = CGEventCreateMouseEvent(self.source, kind, at, button);
                if !event.is_null() {
                    CGEventSetFlags(event, self.flags);
                    CGEventSetIntegerValueField(event, FIELD_DELTA_X, dx.round() as i64);
                    CGEventSetIntegerValueField(event, FIELD_DELTA_Y, dy.round() as i64);
                }
                Self::post(event)
            }
        }
        fn button(&mut self, button: Button, down: bool) -> Result<()> {
            let index = button as usize;
            let (kind, cg_button) = match (button, down) {
                (Button::Left, true) => (1, 0),
                (Button::Left, false) => (2, 0),
                (Button::Right, true) => (3, 1),
                (Button::Right, false) => (4, 1),
                (Button::Middle, true) => (25, 2),
                (Button::Middle, false) => (26, 2),
            };
            let at = self.location();
            let mut count = self.last_down.map_or(1, |(_, _, _, c)| c).max(1);
            if down {
                count = match self.last_down {
                    Some((when, b, p, c))
                        if b == button
                            && when.elapsed() < Duration::from_millis(500)
                            && (p.x - at.x).abs() < 4.0
                            && (p.y - at.y).abs() < 4.0 =>
                    {
                        (c % 3) + 1
                    }
                    _ => 1,
                };
                self.last_down = Some((Instant::now(), button, at, count));
            }
            self.held[index] = down;
            unsafe {
                let event = CGEventCreateMouseEvent(self.source, kind, at, cg_button);
                if !event.is_null() {
                    CGEventSetFlags(event, self.flags);
                    CGEventSetIntegerValueField(event, FIELD_CLICK_STATE, count);
                }
                Self::post(event)
            }
        }
        fn scroll(&mut self, dx: f64, dy: f64) -> Result<()> {
            unsafe {
                // Pixel units; wheel1 is vertical, wheel2 horizontal.
                let event = CGEventCreateScrollWheelEvent2(
                    self.source,
                    0,
                    2,
                    dy.round() as i32,
                    dx.round() as i32,
                    0,
                );
                if !event.is_null() {
                    CGEventSetFlags(event, self.flags);
                }
                Self::post(event)
            }
        }
        fn text(&mut self, text: &str) -> Result<()> {
            let mut chunk: Vec<u16> = Vec::with_capacity(16);
            let flush = |this: &Self, chunk: &mut Vec<u16>| -> Result<()> {
                if chunk.is_empty() {
                    return Ok(());
                }
                this.key(0, true, 0, Some(chunk))?;
                this.key(0, false, 0, Some(chunk))?;
                chunk.clear();
                Ok(())
            };
            for ch in text.chars() {
                let code = match ch {
                    '\n' | '\r' => Some(36),
                    '\t' => Some(48),
                    _ => None,
                };
                if let Some(code) = code {
                    flush(self, &mut chunk)?;
                    self.key(code, true, 0, None)?;
                    self.key(code, false, 0, None)?;
                    continue;
                }
                let mut units = [0u16; 2];
                let encoded = ch.encode_utf16(&mut units);
                // The OS accepts about 20 UTF-16 units per event; never split a surrogate pair.
                if chunk.len() + encoded.len() > 16 {
                    flush(self, &mut chunk)?;
                }
                chunk.extend_from_slice(encoded);
            }
            flush(self, &mut chunk)
        }
        fn combo(&mut self, combo: Combo) -> Result<()> {
            let flags = combo.flags | self.flags;
            self.key(combo.key, true, flags, None)?;
            self.key(combo.key, false, flags, None)
        }
        fn modifiers(&mut self, flags: u64) -> Result<()> {
            // One key event per modifier that changes, each carrying the flags as they are after it.
            let mut now = self.flags;
            for (flag, code) in MODIFIER_KEYS {
                let (was, will) = (now & flag != 0, flags & flag != 0);
                if was == will {
                    continue;
                }
                now = if will { now | flag } else { now & !flag };
                self.key(code, will, now, None)?;
            }
            self.flags = flags;
            Ok(())
        }
        fn system(&mut self, key: SystemKey) -> Result<()> {
            type MakeEvent = unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                u64,
                Point,
                u64,
                f64,
                i64,
                *mut c_void,
                i16,
                i64,
                i64,
            ) -> *mut c_void;
            type Send0 = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
            unsafe {
                let pool = objc_autoreleasePoolPush();
                let class = objc_getClass(c"NSEvent".as_ptr());
                let make = sel_registerName(c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:".as_ptr());
                let cg = sel_registerName(c"CGEvent".as_ptr());
                let make_event: MakeEvent =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let cg_event: Send0 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let mut result = Ok(());
                // data1: the key in the high half, and 0xA00 for down or 0xB00 for up in the low half.
                for state in [0xA_i64, 0xB] {
                    let data1 = (key.nx() << 16) | (state << 8);
                    let ns = make_event(
                        class,
                        make,
                        14,
                        Point::default(),
                        self.flags,
                        0.0,
                        0,
                        std::ptr::null_mut(),
                        8,
                        data1,
                        -1,
                    );
                    let event = if ns.is_null() {
                        std::ptr::null_mut()
                    } else {
                        cg_event(ns, cg)
                    };
                    if event.is_null() {
                        result = Err(anyhow::anyhow!("could not create system key event"));
                    } else {
                        CGEventPost(SESSION_TAP, event); // owned by the NSEvent: not released here
                    }
                }
                objc_autoreleasePoolPop(pool);
                result
            }
        }
    }
    impl Drop for MacPoster {
        fn drop(&mut self) {
            if !self.source.is_null() {
                unsafe { CFRelease(self.source) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(frame: &str) -> Result<Event> {
        parse_frame(frame).expect("input frame")
    }
    #[test]
    fn parses_the_five_message_types() {
        assert_eq!(
            parse(r#"{"type":"pointer.move","data":{"dx":3,"dy":-1.5}}"#).unwrap(),
            Event::Move { dx: 3.0, dy: -1.5 }
        );
        assert_eq!(
            parse(r#"{"data":{"dx":0,"dy":12},"type":"pointer.scroll"}"#).unwrap(),
            Event::Scroll { dx: 0.0, dy: 12.0 }
        );
        assert_eq!(
            parse(r#"{"type":"pointer.button","data":{"button":"right","down":true}}"#).unwrap(),
            Event::Button {
                button: Button::Right,
                down: true
            }
        );
        assert_eq!(
            parse(r#"{"type":"key.text","data":{"text":"héllo\n"}}"#).unwrap(),
            Event::Text("héllo\n".into())
        );
        assert_eq!(
            parse(r#"{"type":"key.combo","data":{"keys":["cmd","shift","4"]}}"#).unwrap(),
            Event::Combo(Combo {
                flags: CMD | SHIFT,
                key: 21
            })
        );
        assert_eq!(
            parse(r#"{"type":"key.combo","data":{"keys":"ctrl+Left"}}"#).unwrap(),
            Event::Combo(Combo {
                flags: CONTROL,
                key: 123
            })
        );
    }
    #[test]
    fn parses_held_modifiers_and_system_keys() {
        assert_eq!(
            parse(r#"{"type":"key.modifiers","data":{"keys":["cmd","Shift","option","control","fn"]}}"#).unwrap(),
            Event::Modifiers(CMD | SHIFT | OPTION | CONTROL | FN)
        );
        assert_eq!(
            parse(r#"{"type":"key.modifiers","data":{"keys":[]}}"#).unwrap(),
            Event::Modifiers(0),
            "an empty set releases everything"
        );
        for (name, key) in [
            ("volumeup", SystemKey::VolumeUp),
            ("volumedown", SystemKey::VolumeDown),
            ("mute", SystemKey::Mute),
            ("brightnessup", SystemKey::BrightnessUp),
            ("brightnessdown", SystemKey::BrightnessDown),
            ("playpause", SystemKey::PlayPause),
            ("next", SystemKey::Next),
            ("previous", SystemKey::Previous),
        ] {
            let frame = format!(r#"{{"type":"key.system","data":{{"key":"{name}"}}}}"#);
            assert_eq!(parse(&frame).unwrap(), Event::System(key));
            assert_eq!(key.name(), name);
        }
        for bad in [
            r#"{"type":"key.modifiers","data":{"keys":["a"]}}"#,
            r#"{"type":"key.modifiers","data":{"keys":["cmd","tab"]}}"#,
            r#"{"type":"key.modifiers","data":{"keys":"cmd"}}"#,
            r#"{"type":"key.system","data":{"key":"eject"}}"#,
            r#"{"type":"key.system","data":{}}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn rejects_bad_input_and_ignores_other_messages() {
        assert!(parse_frame(r#"{"type":"slot.down","data":{"slotId":"a"}}"#).is_none());
        // Another message that merely contains the words is not an input event either.
        assert!(
            parse_frame(r#"{"type":"slots.show","params":{"title":"\"pointer.move\""}}"#).is_none()
        );
        for bad in [
            r#"{"type":"pointer.move","data":{"dx":"x","dy":1}}"#,
            r#"{"type":"pointer.move","data":{"dx":1e9,"dy":1}}"#,
            r#"{"type":"pointer.button","data":{"button":"back","down":true}}"#,
            r#"{"type":"key.text","data":{"text":""}}"#,
            r#"{"type":"key.combo","data":{"keys":["cmd"]}}"#,
            r#"{"type":"key.combo","data":{"keys":["a","b"]}}"#,
            r#"{"type":"key.combo","data":{"keys":["cmd","nope"]}}"#,
            r#"{"type":"key.combo","data":{"keys":[]}}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let long = format!(
            r#"{{"type":"key.text","data":{{"text":"{}"}}}}"#,
            "a".repeat(MAX_TEXT_CHARS + 1)
        );
        assert!(parse(&long).is_err());
    }
    #[test]
    fn coalescing_sums_runs_and_keeps_order() {
        let m = |dx, dy| Event::Move { dx, dy };
        let click = Event::Button {
            button: Button::Left,
            down: true,
        };
        let out = coalesce(vec![
            m(1.0, 1.0),
            m(2.0, -1.0),
            Event::Scroll { dx: 0.0, dy: 3.0 },
            Event::Scroll { dx: 1.0, dy: 4.0 },
            click.clone(),
            m(5.0, 5.0),
            m(1.0, 1.0),
        ]);
        assert_eq!(
            out,
            vec![
                m(3.0, 0.0),
                Event::Scroll { dx: 1.0, dy: 7.0 },
                click,
                m(6.0, 6.0)
            ]
        );
    }
    #[derive(Default)]
    struct Recorder(Vec<String>);
    impl Poster for Recorder {
        fn trusted(&mut self) -> bool {
            true
        }
        fn move_by(&mut self, dx: f64, dy: f64) -> Result<()> {
            self.0.push(format!("move {dx} {dy}"));
            Ok(())
        }
        fn button(&mut self, b: Button, down: bool) -> Result<()> {
            self.0.push(format!("button {b:?} {down}"));
            Ok(())
        }
        fn scroll(&mut self, dx: f64, dy: f64) -> Result<()> {
            self.0.push(format!("scroll {dx} {dy}"));
            Ok(())
        }
        fn text(&mut self, t: &str) -> Result<()> {
            self.0.push(format!("text {t}"));
            Ok(())
        }
        fn combo(&mut self, c: Combo) -> Result<()> {
            self.0.push(format!("combo {} {}", c.flags, c.key));
            Ok(())
        }
        fn modifiers(&mut self, flags: u64) -> Result<()> {
            self.0.push(format!("modifiers {flags}"));
            Ok(())
        }
        fn system(&mut self, key: SystemKey) -> Result<()> {
            self.0.push(format!("system {}", key.name()));
            Ok(())
        }
    }
    #[test]
    fn apply_routes_every_event_to_the_poster() {
        let mut recorder = Recorder::default();
        for event in coalesce(vec![
            Event::Move { dx: 1.0, dy: 2.0 },
            Event::Move { dx: 1.0, dy: 2.0 },
            Event::Button {
                button: Button::Middle,
                down: false,
            },
            Event::Text("hi".into()),
            Event::Combo(Combo { flags: CMD, key: 8 }),
            Event::Modifiers(CMD | SHIFT),
            Event::System(SystemKey::VolumeUp),
        ]) {
            apply(&mut recorder, &event).unwrap();
        }
        assert_eq!(
            recorder.0,
            [
                "move 2 4",
                "button Middle false",
                "text hi",
                "combo 1048576 8",
                "modifiers 1179648",
                "system volumeup"
            ]
        );
    }
    #[test]
    fn key_table_covers_letters_digits_and_navigation() {
        for c in 'a'..='z' {
            assert!(keycode(&c.to_string()).is_some(), "{c}");
        }
        for c in '0'..='9' {
            assert!(keycode(&c.to_string()).is_some(), "{c}");
        }
        for name in ["return", "tab", "space", "esc", "left", "pagedown", "f12"] {
            assert!(keycode(name).is_some(), "{name}");
        }
        // Every code is unique: a typo in the table would alias two keys.
        let mut seen = std::collections::HashSet::new();
        for name in [
            "a",
            "s",
            "d",
            "f",
            "h",
            "g",
            "z",
            "x",
            "c",
            "v",
            "b",
            "q",
            "w",
            "e",
            "r",
            "y",
            "t",
            "1",
            "2",
            "3",
            "4",
            "6",
            "5",
            "=",
            "9",
            "7",
            "-",
            "8",
            "0",
            "]",
            "o",
            "u",
            "[",
            "i",
            "p",
            "return",
            "l",
            "j",
            "'",
            "k",
            ";",
            "\\",
            ",",
            "/",
            "n",
            "m",
            ".",
            "tab",
            "space",
            "`",
            "delete",
            "escape",
            "forwarddelete",
            "home",
            "end",
            "pageup",
            "pagedown",
            "left",
            "right",
            "down",
            "up",
            "f1",
            "f2",
            "f3",
            "f4",
            "f5",
            "f6",
            "f7",
            "f8",
            "f9",
            "f10",
            "f11",
            "f12",
            "f13",
            "f14",
            "f15",
            "f16",
            "f17",
            "f18",
            "f19",
            "f20",
        ] {
            assert!(
                seen.insert(keycode(name).unwrap()),
                "duplicate code for {name}"
            );
        }
    }
}
