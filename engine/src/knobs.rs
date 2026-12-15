//! First-party dial actions on this Mac: system volume, screen brightness, media scrub.
//!
//! The volume action also runs as **keys** (`mode` setting: mute, up, down), so this module is also the
//! key face sampler for volume keys.
//!
//! Their live values are sampled **only while a phone shows the slot** (`slots.show` is the visible set):
//! with no such slot the sampler task sleeps on a `Notify` and does no work at all. A rotate, push or
//! key press is applied at once and wakes the sampler, which is the only writer of the dial's feedback
//! and the key's face value, so a change made on the Mac itself (keyboard, menu bar, another app)
//! reaches the phone on the next sample.
//!
//! Volume is read and written through an [`AudioSink`], so tests drive keys and dials with a fake
//! instead of Core Audio; the engine wires [`CoreAudioSink`].
//!
//! Only public APIs are used, except brightness, which has no public API on Apple Silicon: it loads
//! `DisplayServices` (a private framework, stable since macOS 10.12) at run time with `dlopen`, so a Mac
//! without it reports "unavailable" instead of failing to start.
use crate::host::Host;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Notify;

/// Wakes the sampler: a slot became visible.
pub static WAKE: Notify = Notify::const_new();
/// Asks the sampler to read now, ahead of its schedule: a dial was turned or pushed.
static POKE: Notify = Notify::const_new();

/// Percent a volume or brightness dial moves per detent, and a volume key per press.
const STEP_PERCENT: f64 = 5.0;
/// Seconds a scrub dial seeks per detent.
const STEP_SECONDS: i64 = 5;

/// What a volume key does: `mute` toggles mute, `up` and `down` step the level by 5 %.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VolumeMode {
    Mute,
    Up,
    Down,
}
/// The `mode` setting of a volume key: mute (the default when the setting is absent), up or down.
/// Any other value, including a non-string, is refused.
pub fn volume_mode(settings: &Value) -> Result<VolumeMode> {
    let Some(mode) = settings.get("mode").filter(|mode| !mode.is_null()) else {
        return Ok(VolumeMode::Mute);
    };
    match mode.as_str() {
        Some("mute") => Ok(VolumeMode::Mute),
        Some("up") => Ok(VolumeMode::Up),
        Some("down") => Ok(VolumeMode::Down),
        _ => bail!("mode must be mute, up or down"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Volume,
    Brightness,
    Scrub,
}
impl Kind {
    pub fn of(action: &str) -> Option<Kind> {
        match action
            .strip_prefix(crate::computer::PLUGIN_ID)?
            .strip_prefix('.')?
        {
            "volume" => Some(Kind::Volume),
            "brightness" => Some(Kind::Brightness),
            "scrub" => Some(Kind::Scrub),
            _ => None,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Kind::Volume => "Volume",
            Kind::Brightness => "Brightness",
            Kind::Scrub => "Scrub",
        }
    }
    fn push(self) -> Option<&'static str> {
        match self {
            Kind::Volume => Some("Mute"),
            Kind::Brightness => None,
            Kind::Scrub => Some("Play / pause"),
        }
    }
    /// How often the Mac is asked while a phone shows the dial. Scrub starts a process, so it is the slowest.
    fn period(self) -> Duration {
        Duration::from_millis(match self {
            Kind::Volume => 400,
            Kind::Brightness => 1500,
            Kind::Scrub => 1000,
        })
    }
}

/// What a dial shows: a line of text and, when there is a range, how far through it (0..1).
#[derive(Clone, PartialEq, Debug)]
pub struct Reading {
    pub value: String,
    pub level: Option<f64>,
}
impl Reading {
    fn none(text: &str) -> Self {
        Reading {
            value: text.into(),
            level: None,
        }
    }
}

/// The strip layout of every first-party dial: a quiet title over one large value. The arc around the
/// dial itself carries the level (`dial.render.level`), so no bar repeats it on the strip.
pub fn layout(kind: Kind) -> Value {
    let size = if kind == Kind::Scrub { 24 } else { 36 };
    json!({"id":"duodeck.level","items":[
        {"key":"title","type":"text","rect":[12,8,176,22],"alignment":"left","color":"#9a9aa4","font":{"size":16,"weight":600}},
        {"key":"value","type":"text","rect":[12,38,176,52],"alignment":"left","font":{"size":size,"weight":700}},
    ]})
}
pub fn initial_feedback(kind: Kind) -> crate::dials::Feedback {
    let mut triggers = json!({"rotate":kind.title()});
    if let Some(push) = kind.push() {
        triggers["push"] = json!(push);
    }
    crate::dials::Feedback {
        layout: layout(kind),
        values: json!({"title":kind.title()}),
        triggers,
        level: None,
    }
}

/// `m:ss`, or `h:mm:ss` from an hour.
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
fn percent(level: f64) -> String {
    format!("{}%", (level * 100.0).round() as i64)
}

// ---- the audio sink ---------------------------------------------------------------------------------------

/// What the sink reads: the output device's level (0..1), or `None` when it has no volume control
/// (HDMI, some DACs), and whether it is muted.
#[derive(Clone, PartialEq, Debug)]
pub struct VolumeState {
    pub level: Option<f64>,
    pub muted: bool,
}
/// A volume state as the dial's strip line: the exact text the volume dial has always shown.
pub fn volume_reading(state: &VolumeState) -> Reading {
    match state.level {
        None => Reading::none("No volume control"),
        Some(_) if state.muted => Reading {
            value: "Muted".into(),
            level: Some(0.0),
        },
        Some(level) => Reading {
            value: percent(level),
            level: Some(level),
        },
    }
}
/// A volume state as a key face: the live muted state and the level percentage (`null` without a control).
pub fn volume_value(state: &VolumeState) -> Value {
    json!({"kind":"volume","muted":state.muted,
        "percent": state.level.map(|level| (level * 100.0).round() as i64)})
}

/// Where volume readings and writes go. The engine wires [`CoreAudioSink`]; tests inject a fake, so
/// keys and dials run with no real audio.
pub trait AudioSink: Send + Sync + 'static {
    /// The default output device's volume.
    fn volume(&self) -> Result<VolumeState>;
    /// Moves the level by a signed fraction of full scale; turning up from muted unmutes.
    fn step_volume(&self, delta: f64) -> Result<()>;
    /// Flips mute.
    fn toggle_mute(&self) -> Result<()>;
}
/// The production sink: the default output device through Core Audio.
pub struct CoreAudioSink;
impl AudioSink for CoreAudioSink {
    fn volume(&self) -> Result<VolumeState> {
        mac::volume()
    }
    fn step_volume(&self, delta: f64) -> Result<()> {
        mac::step_volume(delta)
    }
    fn toggle_mute(&self) -> Result<()> {
        mac::toggle_mute()
    }
}
/// The sink the engine's own callers use; its tests pass a fake instead.
pub fn core_audio() -> Arc<dyn AudioSink> {
    Arc::new(CoreAudioSink)
}

/// Turns a dial `ticks` detents (clockwise positive). Runs off the async threads: the sink can block.
pub async fn rotate(kind: Kind, ticks: i64, sink: &Arc<dyn AudioSink>) -> Result<()> {
    let ticks = ticks.clamp(-1000, 1000);
    match kind {
        Kind::Volume => {
            let delta = ticks as f64 * STEP_PERCENT / 100.0;
            let sink = sink.clone();
            blocking(move || sink.step_volume(delta)).await
        }
        Kind::Brightness => {
            blocking(move || mac::step_brightness(ticks as f64 * STEP_PERCENT / 100.0)).await
        }
        Kind::Scrub => scrub_command(&format!("seek({})", ticks * STEP_SECONDS))
            .await
            .map(|_| ()),
    }
}
/// Pushes the dial: mute for volume, play/pause for scrub.
pub async fn push(kind: Kind, sink: &Arc<dyn AudioSink>) -> Result<()> {
    match kind {
        Kind::Volume => {
            let sink = sink.clone();
            blocking(move || sink.toggle_mute()).await
        }
        Kind::Brightness => Ok(()),
        Kind::Scrub => scrub_command("toggle()").await.map(|_| ()),
    }
}
/// A volume key press: `mute` flips mute, `up` and `down` step the level by 5 %. The sampler is poked
/// so the key's face (and any visible dial) follow the press at once, not on the next schedule.
pub async fn press_volume(mode: VolumeMode, sink: Arc<dyn AudioSink>) -> Result<()> {
    let pressed = match mode {
        VolumeMode::Mute => blocking(move || sink.toggle_mute()).await,
        VolumeMode::Up => blocking(move || sink.step_volume(STEP_PERCENT / 100.0)).await,
        VolumeMode::Down => blocking(move || sink.step_volume(-STEP_PERCENT / 100.0)).await,
    };
    POKE.notify_one();
    pressed
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(f)).await {
        Ok(joined) => joined?,
        Err(_) => bail!("the system did not answer"),
    }
}

/// One sink read as both a dial reading and a key face; a refusal is the dial's "Unavailable" and a
/// face with no percentage.
async fn read_volume(sink: &Arc<dyn AudioSink>) -> (Reading, Value) {
    let sink = sink.clone();
    match blocking(move || sink.volume()).await {
        Ok(state) => (volume_reading(&state), volume_value(&state)),
        Err(_) => (
            Reading::none("Unavailable"),
            volume_value(&VolumeState {
                level: None,
                muted: false,
            }),
        ),
    }
}
pub async fn sample(kind: Kind, sink: &Arc<dyn AudioSink>) -> Reading {
    match kind {
        Kind::Volume => read_volume(sink).await.0,
        Kind::Brightness => blocking(mac::brightness)
            .await
            .unwrap_or_else(|_| Reading::none("Unavailable")),
        Kind::Scrub => scrub_reading()
            .await
            .unwrap_or_else(|_| Reading::none("Unavailable")),
    }
}

// ---- media scrub: Music and Spotify through their public scripting interfaces -----------------------------
//
// The system-wide "now playing" (MediaRemote) is private and restricted for third parties from macOS 15.4, so
// scrub follows the two players that can be scripted. The first run asks the user for Automation permission.
const SCRUB_SCRIPT: &str = r#"
function players() {
  const found = [];
  for (const name of ['Music', 'Spotify']) {
    try {
      const app = Application(name);
      if (!app.running()) continue;
      const playing = app.playerState() === 'playing';
      const raw = app.currentTrack.duration();
      found.push({ name, app, playing, seconds: name === 'Spotify' ? raw / 1000 : raw });
    } catch (e) {}
  }
  return found.sort((a, b) => Number(b.playing) - Number(a.playing))[0];
}
function seek(delta) {
  const p = players();
  if (!p) return JSON.stringify({});
  p.app.playerPosition = Math.min(Math.max(0, p.app.playerPosition() + delta), Math.max(0, p.seconds - 1));
  return state(p);
}
function toggle() {
  const p = players();
  if (!p) return JSON.stringify({});
  p.app.playpause();
  return state(p);
}
function state(p) {
  return JSON.stringify({ app: p.name, playing: p.playing, position: p.app.playerPosition(), duration: p.seconds });
}
function read() { const p = players(); return p ? state(p) : JSON.stringify({}); }
"#;
async fn scrub_command(call: &str) -> Result<Value> {
    // `call` is built from integers and fixed names only, never from a phone-supplied string.
    let script = format!("{SCRUB_SCRIPT}\n{call};");
    let mut command = tokio::process::Command::new("/usr/bin/osascript");
    command
        .args(["-l", "JavaScript", "-e", &script])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(4), command.output()).await??;
    if !output.status.success() {
        bail!("scripting the player failed (Automation permission?)");
    }
    Ok(serde_json::from_slice(&output.stdout).unwrap_or(json!({})))
}
async fn scrub_reading() -> Result<Reading> {
    Ok(scrub_state(&scrub_command("read()").await?))
}
/// A player's state as dial text; nothing playing is a plain sentence.
pub fn scrub_state(state: &Value) -> Reading {
    let (Some(position), Some(duration)) = (state["position"].as_f64(), state["duration"].as_f64())
    else {
        return Reading::none("Nothing playing");
    };
    Reading {
        value: format!("{} / {}", clock(position), clock(duration)),
        level: (duration > 0.0).then(|| (position / duration).clamp(0.0, 1.0)),
    }
}

// ---- the sampler -----------------------------------------------------------------------------------------

impl Host {
    /// The first-party dials a phone is showing right now: (device, position, kind).
    pub(crate) fn visible_knobs(&self) -> Vec<(String, usize, Kind)> {
        let mut found = Vec::new();
        for (device, deck) in &self.decks {
            for (position, slot) in &deck.slots {
                if slot.controller == "Encoder"
                    && slot.plugin == crate::computer::PLUGIN_ID
                    && let Some(kind) = Kind::of(&slot.action)
                {
                    found.push((device.clone(), *position, kind));
                }
            }
        }
        found
    }
    /// Stores a reading as the dial's feedback and tells the phone, only if it changed.
    pub(crate) fn apply_reading(
        &mut self,
        device: &str,
        position: usize,
        kind: Kind,
        reading: &Reading,
    ) {
        let Some(deck) = self.decks.get_mut(device) else {
            return;
        };
        let Some(slot) = deck.slots.get_mut(&position) else {
            return;
        };
        if Kind::of(&slot.action) != Some(kind) {
            return;
        }
        let feedback = &mut slot.feedback;
        let level = reading.level.map(|l| (l * 1000.0).round() / 1000.0);
        let text = json!(reading.value);
        if feedback.level == level && feedback.values["value"] == text {
            return;
        }
        feedback.level = level;
        feedback.values["value"] = text;
        let _ = deck.tx.send(slot.feedback.render(&slot.context));
    }
}

/// Runs for the life of the engine; costs nothing while no first-party dial is visible.
pub async fn run(shared: std::sync::Arc<tokio::sync::Mutex<Host>>) {
    let mut last: HashMap<Kind, tokio::time::Instant> = HashMap::new();
    loop {
        let wanted = shared.lock().await.visible_knobs();
        if wanted.is_empty() {
            last.clear();
            WAKE.notified().await;
            continue;
        }
        let now = tokio::time::Instant::now();
        let mut due: Vec<Kind> = Vec::new();
        for (_, _, kind) in &wanted {
            if !due.contains(kind)
                && last
                    .get(kind)
                    .is_none_or(|at| now.duration_since(*at) >= kind.period())
            {
                due.push(*kind);
            }
        }
        if !due.is_empty() {
            let mut readings = HashMap::new();
            for kind in due {
                readings.insert(kind, sample(kind).await);
                last.insert(kind, tokio::time::Instant::now());
            }
            let mut host = shared.lock().await;
            for (device, position, kind) in wanted {
                if let Some(reading) = readings.get(&kind) {
                    host.apply_reading(&device, position, kind, reading);
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            _ = POKE.notified() => { last.clear(); }
        }
    }
}

impl Host {
    /// A dial event for a first-party slot: acts on the Mac, then asks for a fresh reading.
    pub fn knob_event(&self, kind: Kind, event: &str, data: &Value) -> Result<()> {
        match event {
            "dial.rotate" => {
                let ticks = data["ticks"]
                    .as_i64()
                    .filter(|v| i32::try_from(*v).is_ok())
                    .ok_or_else(|| anyhow::anyhow!("ticks must be a signed 32-bit integer"))?;
                if data["pressed"].as_bool().is_none() {
                    bail!("pressed must be boolean");
                }
                tokio::spawn(async move {
                    if let Err(e) = rotate(kind, ticks).await {
                        eprintln!("Dial {kind:?}: {e:#}");
                    }
                    POKE.notify_one();
                });
            }
            "dial.down" => {
                tokio::spawn(async move {
                    if let Err(e) = push(kind).await {
                        eprintln!("Dial {kind:?}: {e:#}");
                    }
                    POKE.notify_one();
                });
            }
            // `dial.up` and touches do nothing: the strip is a display.
            _ => {}
        }
        Ok(())
    }
}

pub fn has_builtin_display() -> bool {
    mac::builtin_display().is_some()
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Reading;
    use anyhow::{Result, bail};
    use std::{ffi::c_void, sync::Mutex};

    /// Read-modify-write of the level must not interleave when detents arrive faster than the system answers.
    static LEVEL: Mutex<()> = Mutex::new(());

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    const fn fourcc(code: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*code)
    }
    const SYSTEM_OBJECT: u32 = 1;
    const GLOBAL: u32 = fourcc(b"glob");
    const OUTPUT: u32 = fourcc(b"outp");
    const DEFAULT_OUTPUT: u32 = fourcc(b"dOut");
    /// `kAudioHardwareServiceDeviceProperty_VirtualMainVolume`: what the menu-bar slider shows.
    const VIRTUAL_MAIN_VOLUME: u32 = fourcc(b"vmvc");
    const MUTE: u32 = fourcc(b"mute");

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectHasProperty(object: u32, address: *const Address) -> u8;
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: u32,
            data: *const c_void,
        ) -> i32;
    }
    fn get<T: Default + Copy>(object: u32, selector: u32, scope: u32) -> Result<T> {
        let address = Address {
            selector,
            scope,
            element: 0,
        };
        let mut value = T::default();
        let mut size = std::mem::size_of::<T>() as u32;
        let status = unsafe {
            if AudioObjectHasProperty(object, &address) == 0 {
                bail!("the output device has no such control");
            }
            AudioObjectGetPropertyData(
                object,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut value as *mut T as *mut c_void,
            )
        };
        if status != 0 {
            bail!("Core Audio error {status}");
        }
        Ok(value)
    }
    fn set<T: Copy>(object: u32, selector: u32, scope: u32, value: T) -> Result<()> {
        let address = Address {
            selector,
            scope,
            element: 0,
        };
        let status = unsafe {
            AudioObjectSetPropertyData(
                object,
                &address,
                0,
                std::ptr::null(),
                std::mem::size_of::<T>() as u32,
                &value as *const T as *const c_void,
            )
        };
        if status != 0 {
            bail!("Core Audio error {status}");
        }
        Ok(())
    }
    fn output_device() -> Result<u32> {
        let device: u32 = get(SYSTEM_OBJECT, DEFAULT_OUTPUT, GLOBAL)?;
        if device == 0 {
            bail!("no output device");
        }
        Ok(device)
    }
    fn muted(device: u32) -> bool {
        get::<u32>(device, MUTE, OUTPUT).is_ok_and(|m| m != 0)
    }
    pub fn volume() -> Result<Reading> {
        let device = output_device()?;
        // A device without a volume control (HDMI, some DACs) cannot be turned: say so.
        let Ok(level) = get::<f32>(device, VIRTUAL_MAIN_VOLUME, OUTPUT) else {
            return Ok(Reading::none("No volume control"));
        };
        let level = (level as f64).clamp(0.0, 1.0);
        Ok(if muted(device) {
            Reading {
                value: "Muted".into(),
                level: Some(0.0),
            }
        } else {
            Reading {
                value: super::percent(level),
                level: Some(level),
            }
        })
    }
    pub fn step_volume(delta: f64) -> Result<()> {
        let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
        let device = output_device()?;
        let level = get::<f32>(device, VIRTUAL_MAIN_VOLUME, OUTPUT)? as f64;
        // As with the keyboard keys, turning the volume up from muted unmutes it.
        if muted(device) {
            set(device, MUTE, OUTPUT, 0u32)?;
            if delta > 0.0 {
                return Ok(());
            }
        }
        set(
            device,
            VIRTUAL_MAIN_VOLUME,
            OUTPUT,
            (level + delta).clamp(0.0, 1.0) as f32,
        )
    }
    pub fn toggle_mute() -> Result<()> {
        let device = output_device()?;
        let now: u32 = get(device, MUTE, OUTPUT)?;
        set(device, MUTE, OUTPUT, u32::from(now == 0))
    }

    // ---- brightness ----
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayIsBuiltin(display: u32) -> u8;
    }
    unsafe extern "C" {
        fn dlopen(path: *const std::ffi::c_char, flags: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
    }
    pub fn builtin_display() -> Option<u32> {
        let mut ids = [0u32; 16];
        let mut count = 0u32;
        unsafe {
            if CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) != 0 {
                return None;
            }
            ids[..count as usize]
                .iter()
                .copied()
                .find(|id| CGDisplayIsBuiltin(*id) != 0)
        }
    }
    type GetBrightness = unsafe extern "C" fn(u32, *mut f32) -> i32;
    type SetBrightness = unsafe extern "C" fn(u32, f32) -> i32;
    /// `DisplayServices` is private: look the two functions up at run time so its absence is an answer, not a crash.
    fn display_services() -> Result<(GetBrightness, SetBrightness)> {
        use std::sync::OnceLock;
        static FUNCTIONS: OnceLock<Option<(usize, usize)>> = OnceLock::new();
        let found = FUNCTIONS.get_or_init(|| unsafe {
            let handle = dlopen(
                c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices"
                    .as_ptr(),
                1,
            );
            if handle.is_null() {
                return None;
            }
            let get = dlsym(handle, c"DisplayServicesGetBrightness".as_ptr());
            let set = dlsym(handle, c"DisplayServicesSetBrightness".as_ptr());
            (!get.is_null() && !set.is_null()).then_some((get as usize, set as usize))
        });
        match found {
            Some((get, set)) => Ok(unsafe {
                (
                    std::mem::transmute::<usize, GetBrightness>(*get),
                    std::mem::transmute::<usize, SetBrightness>(*set),
                )
            }),
            None => bail!("brightness control is not available on this Mac"),
        }
    }
    fn read_brightness(display: u32) -> Result<f64> {
        let (get, _) = display_services()?;
        let mut level = 0f32;
        if unsafe { get(display, &mut level) } != 0 {
            bail!("the display did not report its brightness");
        }
        Ok((level as f64).clamp(0.0, 1.0))
    }
    pub fn brightness() -> Result<Reading> {
        let Some(display) = builtin_display() else {
            return Ok(Reading::none("No built-in display"));
        };
        let level = read_brightness(display)?;
        Ok(Reading {
            value: super::percent(level),
            level: Some(level),
        })
    }
    pub fn step_brightness(delta: f64) -> Result<()> {
        let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(display) = builtin_display() else {
            bail!("no built-in display");
        };
        let (_, set) = display_services()?;
        let level = (read_brightness(display)? + delta).clamp(0.0, 1.0);
        if unsafe { set(display, level as f32) } != 0 {
            bail!("the display refused the new brightness");
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    use super::Reading;
    use anyhow::{Result, bail};
    pub fn volume() -> Result<Reading> {
        bail!("macOS required")
    }
    pub fn step_volume(_: f64) -> Result<()> {
        bail!("macOS required")
    }
    pub fn toggle_mute() -> Result<()> {
        bail!("macOS required")
    }
    pub fn brightness() -> Result<Reading> {
        bail!("macOS required")
    }
    pub fn step_brightness(_: f64) -> Result<()> {
        bail!("macOS required")
    }
    pub fn builtin_display() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_text() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(83.9), "1:23");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(-4.0), "0:00");
    }
    #[test]
    fn scrub_text_and_level() {
        let r = scrub_state(&json!({"position":60.0,"duration":240.0,"playing":true}));
        assert_eq!(r.value, "1:00 / 4:00");
        assert_eq!(r.level, Some(0.25));
        assert_eq!(scrub_state(&json!({})), Reading::none("Nothing playing"));
        // a position past the end stays on the arc
        let r = scrub_state(&json!({"position":300.0,"duration":240.0}));
        assert_eq!(r.level, Some(1.0));
    }
    /// Reads the real Mac: `cargo test live_mac -- --ignored --nocapture`. Nothing is changed.
    #[tokio::test]
    #[ignore]
    async fn live_mac_readings() {
        for kind in [Kind::Volume, Kind::Brightness, Kind::Scrub] {
            println!("{kind:?}: {:?}", sample(kind).await);
        }
        println!("built-in display: {}", has_builtin_display());
    }
    #[test]
    fn kinds_come_from_the_action_id() {
        assert_eq!(Kind::of("com.duodeck.computer.volume"), Some(Kind::Volume));
        assert_eq!(Kind::of("com.duodeck.computer.scrub"), Some(Kind::Scrub));
        assert_eq!(Kind::of("com.duodeck.computer.media"), None);
        assert_eq!(Kind::of("com.other.volume"), None);
    }
}
