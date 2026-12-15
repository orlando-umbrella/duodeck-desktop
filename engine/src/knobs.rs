//! First-party dial actions on this Mac: system volume, screen brightness, media scrub. The volume
//! action also runs as **keys** (its `mode` setting picks mute, the default, or a step up or down), and
//! a volume key's face is the live state, written by the same sampler.
//!
//! Their live values are sampled **only while a phone shows the slot** (`slots.show` is the visible set):
//! with no such slot the sampler task sleeps on a `Notify` and does no work at all. A rotate, push or
//! key press is applied at once and wakes the sampler, which is the only writer of the dial's feedback
//! and of a volume key's title, so a change made on the Mac itself (keyboard, menu bar, another app)
//! reaches the phone on the next sample.
//!
//! Volume reaches the system through an [`AudioSink`] so the key paths are testable without real audio.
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

/// Percent a volume or brightness dial moves per detent, and a volume key's up/down step.
pub(crate) const STEP_PERCENT: f64 = 5.0;
/// Seconds a scrub dial seeks per detent.
const STEP_SECONDS: i64 = 5;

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

/// The default output device's volume: a 0..1 level, or `None` when the device has no volume control
/// (HDMI, some DACs). Read through an [`AudioSink`], so tests need no real audio.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct VolumeState {
    pub level: Option<f64>,
    pub muted: bool,
}
impl VolumeState {
    /// The dial's reading: `Muted` (an empty arc) or the level; a device without a volume control says so.
    fn reading(self) -> Reading {
        let Some(level) = self.level else {
            return Reading::none("No volume control");
        };
        if self.muted {
            Reading {
                value: "Muted".into(),
                level: Some(0.0),
            }
        } else {
            Reading {
                value: percent(level),
                level: Some(level),
            }
        }
    }
    /// A key's face: the mute state and the level together.
    fn face(self) -> String {
        match self.level {
            None => "No volume control".into(),
            Some(level) if self.muted => format!("Muted {}", percent(level)),
            Some(level) => percent(level),
        }
    }
}

/// The `mode` setting of a volume key: toggle mute (the default), or step the level up or down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VolumeMode {
    Mute,
    Up,
    Down,
}
impl VolumeMode {
    /// An absent `mode` means mute; anything but `mute`, `up` or `down` is refused.
    pub fn parse(settings: &Value) -> Result<Self> {
        let mode = match settings.get("mode") {
            None => "mute",
            Some(value) => value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("mode must be mute, up or down"))?,
        };
        match mode {
            "mute" => Ok(Self::Mute),
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            _ => bail!("mode must be mute, up or down"),
        }
    }
}

/// Where the volume paths reach the system's audio. The production sink is Core Audio
/// ([`CoreAudioSink`]); tests inject a fake, so mute and up/down are testable without real audio.
pub trait AudioSink: Send + Sync {
    /// The default output device's level and mute state.
    fn volume(&self) -> Result<VolumeState>;
    /// Moves the level by a fraction of the full range; turning up from muted unmutes.
    fn step_volume(&self, delta: f64) -> Result<()>;
    /// Flips the default output device's mute state.
    fn toggle_mute(&self) -> Result<()>;
}

/// The production sink: Core Audio on the default output device.
pub struct CoreAudioSink;
impl AudioSink for CoreAudioSink {
    fn volume(&self) -> Result<VolumeState> {
        mac::volume_state()
    }
    fn step_volume(&self, delta: f64) -> Result<()> {
        mac::step_volume(delta)
    }
    fn toggle_mute(&self) -> Result<()> {
        mac::toggle_mute()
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

/// Turns a dial `ticks` detents (clockwise positive). Runs off the async threads: the system calls can block.
pub async fn rotate(kind: Kind, ticks: i64, audio: Arc<dyn AudioSink>) -> Result<()> {
    let ticks = ticks.clamp(-1000, 1000);
    match kind {
        Kind::Volume => {
            blocking(move || audio.step_volume(ticks as f64 * STEP_PERCENT / 100.0)).await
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
pub async fn push(kind: Kind, audio: Arc<dyn AudioSink>) -> Result<()> {
    match kind {
        Kind::Volume => blocking(move || audio.toggle_mute()).await,
        Kind::Brightness => Ok(()),
        Kind::Scrub => scrub_command("toggle()").await.map(|_| ()),
    }
}
/// Runs a blocking system call off the async threads, with a timeout. Also the seam `computer.rs`'s
/// volume keys use to reach an [`AudioSink`].
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(f)).await {
        Ok(joined) => joined?,
        Err(_) => bail!("the system did not answer"),
    }
}

pub async fn sample(kind: Kind, audio: &Arc<dyn AudioSink>) -> Reading {
    let reading = match kind {
        Kind::Volume => {
            let sink = audio.clone();
            blocking(move || sink.volume())
                .await
                .map(VolumeState::reading)
        }
        Kind::Brightness => blocking(mac::brightness).await,
        Kind::Scrub => scrub_reading().await,
    };
    reading.unwrap_or_else(|_| Reading::none("Unavailable"))
}

/// Asks the sampler to read now, ahead of its schedule: a volume key was pressed.
pub(crate) fn poke() {
    POKE.notify_one();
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
    /// The first-party dials a phone is showing right now, and the volume keys: (device, position, kind).
    pub(crate) fn visible_knobs(&self) -> Vec<(String, usize, Kind)> {
        let mut found = Vec::new();
        for (device, deck) in &self.decks {
            for (position, slot) in &deck.slots {
                if slot.plugin == crate::computer::PLUGIN_ID
                    && let Some(kind) = Kind::of(&slot.action)
                    && (slot.controller == "Encoder"
                        || (slot.controller == "Keypad" && kind == Kind::Volume))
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
    /// Stores a volume reading where the slot's controller shows it: a dial's strip feedback, or a key's
    /// face (the mute state and the level as its title). `None` is "the system did not answer".
    pub(crate) fn apply_volume(
        &mut self,
        device: &str,
        position: usize,
        state: Option<&VolumeState>,
    ) {
        let Some((controller, action)) = self
            .decks
            .get(device)
            .and_then(|deck| deck.slots.get(&position))
            .map(|slot| (slot.controller.clone(), slot.action.clone()))
        else {
            return;
        };
        if Kind::of(&action) != Some(Kind::Volume) {
            return;
        }
        match controller.as_str() {
            "Encoder" => {
                let reading = state
                    .map(|state| state.reading())
                    .unwrap_or_else(|| Reading::none("Unavailable"));
                self.apply_reading(device, position, Kind::Volume, &reading);
            }
            "Keypad" => {
                let face = state
                    .map(|state| state.face())
                    .unwrap_or_else(|| "Unavailable".to_owned());
                let Some(deck) = self.decks.get_mut(device) else {
                    return;
                };
                let Some(slot) = deck.slots.get_mut(&position) else {
                    return;
                };
                let Some(visual) = slot.visuals.get_mut(slot.state) else {
                    return;
                };
                if visual.title.as_deref() == Some(face.as_str()) {
                    return;
                }
                visual.title = Some(face);
                let _ = deck.tx.send(Host::render(deck, position));
            }
            _ => {}
        }
    }
}

/// Runs for the life of the engine; costs nothing while no first-party dial or volume key is visible.
pub async fn run(shared: std::sync::Arc<tokio::sync::Mutex<Host>>) {
    let mut last: HashMap<Kind, tokio::time::Instant> = HashMap::new();
    loop {
        let (wanted, audio) = {
            let host = shared.lock().await;
            (host.visible_knobs(), host.audio.clone())
        };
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
            // One volume read serves every visible volume slot, dials and keys alike.
            let mut volume: Option<VolumeState> = None;
            let mut readings: HashMap<Kind, Reading> = HashMap::new();
            for kind in due {
                match kind {
                    Kind::Volume => {
                        let sink = audio.clone();
                        volume = blocking(move || sink.volume()).await.ok();
                    }
                    _ => {
                        readings.insert(kind, sample(kind, &audio).await);
                    }
                }
                last.insert(kind, tokio::time::Instant::now());
            }
            let mut host = shared.lock().await;
            for (device, position, kind) in wanted {
                match kind {
                    Kind::Volume => host.apply_volume(&device, position, volume.as_ref()),
                    _ => {
                        if let Some(reading) = readings.get(&kind) {
                            host.apply_reading(&device, position, kind, reading);
                        }
                    }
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
        let audio = self.audio.clone();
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
                    if let Err(e) = rotate(kind, ticks, audio).await {
                        eprintln!("Dial {kind:?}: {e:#}");
                    }
                    POKE.notify_one();
                });
            }
            "dial.down" => {
                tokio::spawn(async move {
                    if let Err(e) = push(kind, audio).await {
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
    use super::{Reading, VolumeState};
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
    pub fn volume_state() -> Result<VolumeState> {
        let device = output_device()?;
        // A device without a volume control (HDMI, some DACs) cannot be turned: the level is `None`.
        let level = get::<f32>(device, VIRTUAL_MAIN_VOLUME, OUTPUT)
            .ok()
            .map(|level| (level as f64).clamp(0.0, 1.0));
        Ok(VolumeState {
            level,
            muted: level.is_some_and(|_| muted(device)),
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
    use super::{Reading, VolumeState};
    use anyhow::{Result, bail};
    pub fn volume_state() -> Result<VolumeState> {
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
        let audio: Arc<dyn AudioSink> = Arc::new(CoreAudioSink);
        for kind in [Kind::Volume, Kind::Brightness, Kind::Scrub] {
            println!("{kind:?}: {:?}", sample(kind, &audio).await);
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
    #[test]
    fn volume_declares_the_keypad_controller_too() {
        use crate::computer;
        assert_eq!(
            computer::controllers("com.duodeck.computer.volume"),
            ["Encoder", "Keypad"].as_slice()
        );
        assert_eq!(
            computer::controllers("com.duodeck.computer.brightness"),
            ["Encoder"].as_slice()
        );
        assert_eq!(
            computer::controllers("com.duodeck.computer.scrub"),
            ["Encoder"].as_slice()
        );
        assert_eq!(
            computer::controllers("com.duodeck.computer.media"),
            ["Keypad"].as_slice()
        );
        // The catalogue the phone reads in `engine.info` agrees.
        let info = computer::info();
        let volume = info["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == "com.duodeck.computer.volume")
            .unwrap();
        assert_eq!(volume["controllers"], json!(["Encoder", "Keypad"]));
    }
    #[test]
    fn volume_key_mode_parses_with_mute_as_the_default() {
        assert_eq!(VolumeMode::parse(&json!({})).unwrap(), VolumeMode::Mute);
        assert_eq!(
            VolumeMode::parse(&json!({"mode":"mute"})).unwrap(),
            VolumeMode::Mute
        );
        assert_eq!(
            VolumeMode::parse(&json!({"mode":"up"})).unwrap(),
            VolumeMode::Up
        );
        assert_eq!(
            VolumeMode::parse(&json!({"mode":"down"})).unwrap(),
            VolumeMode::Down
        );
        for bad in [
            json!({"mode":"louder"}),
            json!({"mode":""}),
            json!({"mode":5}),
            json!({"mode":null}),
            json!({"mode":["mute"]}),
        ] {
            let error = VolumeMode::parse(&bad).unwrap_err().to_string();
            assert!(
                error.contains("mode must be mute, up or down"),
                "{bad}: {error}"
            );
        }
    }

    // ---- the volume keys, driven through a fake sink and the visible-slot sampler ----------------------------

    /// The fake sink: level and mute in memory, plus a record of what the engine did to them.
    struct FakeAudio {
        state: std::sync::Mutex<VolumeState>,
        toggles: std::sync::atomic::AtomicUsize,
        steps: std::sync::Mutex<Vec<f64>>,
    }
    impl AudioSink for FakeAudio {
        fn volume(&self) -> Result<VolumeState> {
            Ok(*self.state.lock().unwrap())
        }
        fn step_volume(&self, delta: f64) -> Result<()> {
            let mut state = self.state.lock().unwrap();
            self.steps.lock().unwrap().push(delta);
            // As Core Audio: turning up from muted unmutes without moving the level.
            if state.muted {
                state.muted = false;
                if delta > 0.0 {
                    return Ok(());
                }
            }
            if let Some(level) = state.level {
                state.level = Some((level + delta).clamp(0.0, 1.0));
            }
            Ok(())
        }
        fn toggle_mute(&self) -> Result<()> {
            self.state.lock().unwrap().muted ^= true;
            self.toggles
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }
    impl FakeAudio {
        /// The sink for a host, and the handle the assertions read.
        fn pair(level: f64) -> (Arc<Self>, Arc<dyn AudioSink>) {
            let sink = Arc::new(Self {
                state: std::sync::Mutex::new(VolumeState {
                    level: Some(level),
                    muted: false,
                }),
                toggles: 0.into(),
                steps: std::sync::Mutex::new(Vec::new()),
            });
            let audio: Arc<dyn AudioSink> = sink.clone();
            (sink, audio)
        }
    }
    /// A host whose audio is the fake sink, like `tests.rs`'s fixture but local to these tests.
    fn host_with(audio: Arc<dyn AudioSink>) -> (tempfile::TempDir, Host) {
        let dir = tempfile::tempdir().unwrap();
        let mut security = crate::security::Security::load(dir.path()).unwrap();
        security.insecure_fixture = true;
        let store_path = dir.path().join("settings.json");
        let host = Host {
            security,
            plugins: Vec::new(),
            profile: crate::model::Profile {
                name: "Default".into(),
                keys: Default::default(),
            },
            store: crate::model::Store::load(&store_path).unwrap(),
            store_path,
            computer_name: "Test Mac".into(),
            decks: HashMap::new(),
            connections: HashMap::new(),
            inspectors: HashMap::new(),
            audio,
        };
        (dir, host)
    }
    /// Shows first-party slots and returns the phone's channel.
    fn show(host: &mut Host, slots: Value) -> tokio::sync::mpsc::UnboundedReceiver<Value> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        host.show_slots(
            "phone",
            "s",
            "Phone",
            tx,
            &json!({"geometry":{"rows":1,"columns":4,"dials":0,"strip":false},"slots":slots}),
            json!(1),
        )
        .unwrap();
        rx
    }
    /// A volume key slot: no settings means the default mode, mute.
    fn key(id: &str, position: usize, settings: Value) -> Value {
        json!({"slotId":id,"position":position,"controller":"Keypad",
            "action":"com.duodeck.computer.volume","settings":settings,"state":0})
    }
    /// The faces already seen but not yet asked for: `face` must not throw away another slot's frame.
    #[derive(Default)]
    struct Faces(std::collections::HashMap<String, std::collections::VecDeque<String>>);
    impl Faces {
        /// The next face a key shows; the initial render (not yet sampled) has no title and is skipped.
        async fn next(
            &mut self,
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
            id: &str,
        ) -> String {
            if let Some(title) = self.0.get_mut(id).and_then(|seen| seen.pop_front()) {
                return title;
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let msg = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .expect("the sampler did not answer")
                    .unwrap();
                if msg["type"] != "slot.render" {
                    continue;
                }
                let (Some(slot), Some(title)) = (
                    msg["data"]["slotId"].as_str(),
                    msg["data"]["title"].as_str(),
                ) else {
                    continue;
                };
                if slot == id {
                    return title.to_owned();
                }
                self.0
                    .entry(slot.to_owned())
                    .or_default()
                    .push_back(title.to_owned());
            }
        }
    }

    #[tokio::test]
    async fn a_mute_key_toggles_mute_and_its_face_follows() {
        let (audio, sink) = FakeAudio::pair(0.5);
        let (_dir, host) = host_with(sink);
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone()));
        // No settings: the mode defaults to mute.
        let mut phone = show(
            &mut *shared.lock().await,
            json!([key("mute", 0, json!({}))]),
        );
        let mut faces = Faces::default();
        assert_eq!(
            shared.lock().await.visible_knobs(),
            vec![("phone".to_owned(), 0, Kind::Volume)]
        );
        assert_eq!(faces.next(&mut phone, "mute").await, "50%");

        // Press: the key toggles mute through the sink, and the face shows both state and level.
        shared
            .lock()
            .await
            .slot_event("phone", "s", "mute", true)
            .unwrap();
        assert_eq!(faces.next(&mut phone, "mute").await, "Muted 50%");
        assert_eq!(audio.toggles.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(audio.steps.lock().unwrap().is_empty());

        // Press again: unmuted, and still no step.
        shared
            .lock()
            .await
            .slot_event("phone", "s", "mute", true)
            .unwrap();
        assert_eq!(faces.next(&mut phone, "mute").await, "50%");
        assert_eq!(audio.toggles.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(audio.steps.lock().unwrap().is_empty());
        sampler.abort();
    }

    #[tokio::test]
    async fn up_and_down_keys_step_the_level_five_percent() {
        let (audio, sink) = FakeAudio::pair(0.5);
        let (_dir, host) = host_with(sink);
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone()));
        let mut phone = show(
            &mut *shared.lock().await,
            json!([
                key("up", 0, json!({"mode":"up"})),
                key("down", 1, json!({"mode":"down"}))
            ]),
        );
        let mut faces = Faces::default();
        assert_eq!(faces.next(&mut phone, "up").await, "50%");
        assert_eq!(faces.next(&mut phone, "down").await, "50%");

        // Press up: the level rises 5%, and both faces show it.
        shared
            .lock()
            .await
            .slot_event("phone", "s", "up", true)
            .unwrap();
        assert_eq!(faces.next(&mut phone, "up").await, "55%");
        assert_eq!(faces.next(&mut phone, "down").await, "55%");

        // Press down: back where it was, and the sink saw exactly one 5% step each way.
        shared
            .lock()
            .await
            .slot_event("phone", "s", "down", true)
            .unwrap();
        assert_eq!(faces.next(&mut phone, "up").await, "50%");
        assert_eq!(faces.next(&mut phone, "down").await, "50%");
        assert_eq!(*audio.steps.lock().unwrap(), vec![0.05, -0.05]);
        assert_eq!(audio.toggles.load(std::sync::atomic::Ordering::SeqCst), 0);
        sampler.abort();
    }
}
