//! First-party dial actions on this Mac: system volume, screen brightness, media scrub.
//!
//! The volume and brightness actions also run as **keys**: `slot.level` sets their level outright and a
//! press mutes (or steps, for a key saved with an older `mode`), so this module is also the key face
//! sampler for those keys.
//!
//! Their live values are sampled **only while a phone shows the slot** (`slots.show` is the visible set):
//! with no such slot the sampler task sleeps on a `Notify` and does no work at all. A rotate, push or
//! key press is applied at once and wakes the sampler, which is the only writer of the dial's feedback
//! and the key's face value, so a change made on the Mac itself (keyboard, menu bar, another app)
//! reaches the phone on the next sample.
//!
//! Volume is read and written through an [`AudioSink`] and brightness through a [`BrightnessBackend`],
//! so tests drive keys and dials with a fake instead of Core Audio or a real display; the engine wires
//! [`CoreAudioSink`] and [`MacBrightness`].
//!
//! Only public APIs are used, except brightness, which has no public API on Apple Silicon: it loads
//! `DisplayServices` (a private framework, stable since macOS 10.12) at run time with `dlopen`, so a Mac
//! without it reports "unavailable" instead of failing to start.
use crate::host::Host;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

/// Wakes the sampler: a slot became visible.
pub static WAKE: Notify = Notify::const_new();
/// Asks the sampler to read now, ahead of its schedule: a dial was turned or pushed.
static POKE: Notify = Notify::const_new();

/// Percent a volume or brightness dial moves per detent, and a volume key per press.
const STEP_PERCENT: f64 = 5.0;
/// Percent a brightness key steps per press, like the macOS brightness keys (not the dial's 5 % detent).
const BRIGHTNESS_KEY_STEP: f64 = 6.25;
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

/// What a brightness key does: `up` and `down` step the level by 6.25 %.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BrightnessMode {
    Up,
    Down,
}
/// The `mode` setting of a brightness key: up (the default when the setting is absent) or down.
/// Any other value, including a non-string, is refused.
pub fn brightness_mode(settings: &Value) -> Result<BrightnessMode> {
    let Some(mode) = settings.get("mode").filter(|mode| !mode.is_null()) else {
        return Ok(BrightnessMode::Up);
    };
    match mode.as_str() {
        Some("up") => Ok(BrightnessMode::Up),
        Some("down") => Ok(BrightnessMode::Down),
        _ => bail!("mode must be up or down"),
    }
}

/// The key actions whose level a phone can set with `slot.level` (`slotLevel` in `engine.info`).
pub const LEVEL_ACTIONS: [&str; 2] = [
    "com.duodeck.computer.volume",
    "com.duodeck.computer.brightness",
];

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
    /// Sets the level (0..1) and unmutes, whatever the level.
    fn set_volume(&self, level: f64) -> Result<()>;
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
    fn set_volume(&self, level: f64) -> Result<()> {
        mac::set_volume(level)
    }
    fn toggle_mute(&self) -> Result<()> {
        mac::toggle_mute()
    }
}
/// The sink the engine's own callers use; its tests pass a fake instead.
pub fn core_audio() -> Arc<dyn AudioSink> {
    Arc::new(CoreAudioSink)
}
/// What the default speakers are playing right now, 0..1.
#[cfg(windows)]
pub fn output_peak() -> Result<f64> {
    mac::output_peak()
}
/// Flips the mute of the default microphone.
#[cfg(windows)]
pub fn toggle_mic_mute() -> Result<()> {
    mac::toggle_mic_mute()
}

/// Where brightness readings and writes go. The engine wires [`MacBrightness`]; tests inject a fake,
/// so keys and dials run with no real display.
pub trait BrightnessBackend: Send + Sync + 'static {
    /// The built-in display's brightness as a dial reading.
    fn brightness(&self) -> Result<Reading>;
    /// Moves the level by a signed fraction of full scale.
    fn step_brightness(&self, delta: f64) -> Result<()>;
    /// Sets the level (0..1).
    fn set_brightness(&self, level: f64) -> Result<()>;
}
/// The production backend: the built-in display through DisplayServices, exactly as before.
pub struct MacBrightness;
impl BrightnessBackend for MacBrightness {
    fn brightness(&self) -> Result<Reading> {
        mac::brightness()
    }
    fn step_brightness(&self, delta: f64) -> Result<()> {
        mac::step_brightness(delta)
    }
    fn set_brightness(&self, level: f64) -> Result<()> {
        mac::set_brightness(level)
    }
}
/// The backend the engine's own callers use; its tests pass a fake instead.
pub fn mac_brightness() -> Arc<dyn BrightnessBackend> {
    Arc::new(MacBrightness)
}
/// A brightness reading as a key face: the level percentage (`null` when it could not be read).
pub fn brightness_value(reading: &Reading) -> Value {
    json!({"kind":"brightness",
        "percent": reading.level.map(|level| (level * 100.0).round() as i64)})
}

/// Turns a dial `ticks` detents (clockwise positive). Runs off the async threads: the backends can block.
pub async fn rotate(
    kind: Kind,
    ticks: i64,
    sink: &Arc<dyn AudioSink>,
    display: &Arc<dyn BrightnessBackend>,
) -> Result<()> {
    let ticks = ticks.clamp(-1000, 1000);
    match kind {
        Kind::Volume => {
            let delta = ticks as f64 * STEP_PERCENT / 100.0;
            let sink = sink.clone();
            blocking(move || sink.step_volume(delta)).await
        }
        Kind::Brightness => {
            let display = display.clone();
            blocking(move || display.step_brightness(ticks as f64 * STEP_PERCENT / 100.0)).await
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
/// A brightness key press: `up` and `down` step the level by 6.25 %, like the macOS brightness keys.
/// The sampler is poked so the key's face (and any visible dial) follow the press at once.
pub async fn press_brightness(
    mode: BrightnessMode,
    display: Arc<dyn BrightnessBackend>,
) -> Result<()> {
    let delta = match mode {
        BrightnessMode::Up => BRIGHTNESS_KEY_STEP,
        BrightnessMode::Down => -BRIGHTNESS_KEY_STEP,
    } / 100.0;
    let pressed = blocking(move || display.step_brightness(delta)).await;
    POKE.notify_one();
    pressed
}

/// Levels on their way to the Mac. A drag sends them faster than the system may take them, so each kind
/// has one writer and one waiting level: a newer level replaces the one still waiting, and the last one
/// sent is always written.
#[derive(Default)]
pub struct LevelWrites(Mutex<HashMap<Kind, Option<f64>>>);
impl LevelWrites {
    pub fn set(
        self: &Arc<Self>,
        kind: Kind,
        level: f64,
        sink: Arc<dyn AudioSink>,
        display: Arc<dyn BrightnessBackend>,
    ) {
        // An entry means a writer is running: it takes the new level when it is done with the last one.
        if self.lock().insert(kind, Some(level)).is_some() {
            return;
        }
        let writes = self.clone();
        tokio::spawn(async move {
            while let Some(level) = writes.next(kind) {
                let (sink, display) = (sink.clone(), display.clone());
                let written = blocking(move || match kind {
                    Kind::Volume => sink.set_volume(level),
                    Kind::Brightness => display.set_brightness(level),
                    Kind::Scrub => bail!("this action has no level to set"),
                })
                .await;
                if let Err(e) = written {
                    eprintln!("Level {kind:?}: {e:#}");
                }
                POKE.notify_one();
            }
        });
    }
    /// The level to write now; with none waiting the writer is done.
    fn next(&self, kind: Kind) -> Option<f64> {
        let mut waiting = self.lock();
        let level = waiting.get_mut(&kind).and_then(Option::take);
        if level.is_none() {
            waiting.remove(&kind);
        }
        level
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Kind, Option<f64>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
static LEVELS: LazyLock<Arc<LevelWrites>> = LazyLock::new(Default::default);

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
pub async fn sample(
    kind: Kind,
    sink: &Arc<dyn AudioSink>,
    display: &Arc<dyn BrightnessBackend>,
) -> Reading {
    match kind {
        Kind::Volume => read_volume(sink).await.0,
        Kind::Brightness => {
            let display = display.clone();
            blocking(move || display.brightness())
                .await
                .unwrap_or_else(|_| Reading::none("Unavailable"))
        }
        Kind::Scrub => scrub_reading()
            .await
            .unwrap_or_else(|_| Reading::none("Unavailable")),
    }
}

// ---- media scrub: Music and Spotify through their public scripting interfaces -----------------------------
//
// The system-wide "now playing" (MediaRemote) is private and restricted for third parties from macOS 15.4, so
// scrub follows the two players that can be scripted. The first run asks the user for Automation permission.
#[cfg(not(windows))]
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
/// Windows: the system media session, whatever player has it (builtins/media/winmedia.rs).
#[cfg(windows)]
async fn scrub_command(call: &str) -> Result<Value> {
    // `call` is "read()", "toggle()" or "seek(<whole seconds>)", built from fixed names and integers.
    let (mode, delta) = match call {
        "read()" => ("read", 0),
        "toggle()" => ("toggle", 0),
        other => (
            "seek",
            other
                .strip_prefix("seek(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.parse::<i64>().ok())
                .context("unknown scrub call")?,
        ),
    };
    let out = crate::builtins::media::winmedia::run(mode, delta).await?;
    Ok(serde_json::from_str(&out).unwrap_or(json!({})))
}
#[cfg(not(windows))]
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
/// Moves the playhead of the playing Music or Spotify track by `delta` seconds (a whole number, never text).
#[cfg(target_os = "macos")]
pub async fn seek(delta: i64) -> Result<()> {
    scrub_command(&format!("seek({delta})")).await.map(|_| ())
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
    /// The volume or brightness keys a phone is showing right now: (device, position, kind).
    pub(crate) fn visible_knob_keys(&self) -> Vec<(String, usize, Kind)> {
        let mut found = Vec::new();
        for (device, deck) in &self.decks {
            if !deck.relay {
                continue;
            }
            for (position, slot) in &deck.slots {
                if slot.controller == "Keypad"
                    && slot.plugin == crate::computer::PLUGIN_ID
                    && let Some(kind) = Kind::of(&slot.action)
                    && LEVEL_ACTIONS.contains(&slot.action.as_str())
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
    /// Stores a reading as a volume or brightness key's face value and renders it, only if it changed.
    /// A reading that is not `fresh` (reused for a key that just appeared) only fills a key that has no
    /// value yet.
    pub(crate) fn apply_knob_face(
        &mut self,
        device: &str,
        position: usize,
        kind: Kind,
        value: &Value,
        fresh: bool,
    ) {
        let Some(deck) = self.decks.get_mut(device) else {
            return;
        };
        let Some(slot) = deck.slots.get_mut(&position) else {
            return;
        };
        if slot.controller != "Keypad"
            || Kind::of(&slot.action) != Some(kind)
            || (!fresh && slot.value.is_some())
            || slot.value.as_ref() == Some(value)
        {
            return;
        }
        slot.value = Some(value.clone());
        slot.value_at = Some(std::time::Instant::now());
        let _ = deck.tx.send(Host::render(deck, position));
    }
}

/// Runs for the life of the engine; costs nothing while no first-party dial or key is visible.
pub async fn run(
    shared: Arc<tokio::sync::Mutex<Host>>,
    sink: Arc<dyn AudioSink>,
    display: Arc<dyn BrightnessBackend>,
) {
    let mut last: HashMap<Kind, tokio::time::Instant> = HashMap::new();
    // The last face each kind's read produced, so a key that just appears gets one at once.
    let mut faces: HashMap<Kind, Value> = HashMap::new();
    loop {
        let (wanted, keys) = {
            let host = shared.lock().await;
            (host.visible_knobs(), host.visible_knob_keys())
        };
        if wanted.is_empty() && keys.is_empty() {
            last.clear();
            faces.clear();
            WAKE.notified().await;
            continue;
        }
        let now = tokio::time::Instant::now();
        let mut due: Vec<Kind> = Vec::new();
        for (_, _, kind) in wanted.iter().chain(&keys) {
            if !due.contains(kind)
                && last
                    .get(kind)
                    .is_none_or(|at| now.duration_since(*at) >= kind.period())
            {
                due.push(*kind);
            }
        }
        let mut readings = HashMap::new();
        for kind in due {
            let reading = match kind {
                Kind::Volume => {
                    let (reading, key_face) = read_volume(&sink).await;
                    faces.insert(kind, key_face);
                    reading
                }
                Kind::Brightness => {
                    let reading = sample(Kind::Brightness, &sink, &display).await;
                    faces.insert(kind, brightness_value(&reading));
                    reading
                }
                Kind::Scrub => sample(Kind::Scrub, &sink, &display).await,
            };
            readings.insert(kind, reading);
            last.insert(kind, tokio::time::Instant::now());
        }
        if !readings.is_empty() || !keys.is_empty() {
            let mut host = shared.lock().await;
            for (device, position, kind) in wanted {
                if let Some(reading) = readings.get(&kind) {
                    host.apply_reading(&device, position, kind, reading);
                }
            }
            // A key read this tick gets the fresh face; one not due still gets the last face, which
            // only fills a key that just appeared and has no value yet.
            for (device, position, kind) in keys {
                if let Some(face) = faces.get(&kind) {
                    host.apply_knob_face(
                        &device,
                        position,
                        kind,
                        face,
                        readings.contains_key(&kind),
                    );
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
    /// `slot.level` from a phone: sets the level of a volume or brightness key it is showing.
    pub fn slot_level(&self, device: &str, session: &str, params: &Value) -> Result<()> {
        let (kind, level) = self.level_target(device, session, params)?;
        LEVELS.set(kind, level, core_audio(), mac_brightness());
        Ok(())
    }
    /// What a `slot.level` request sets, and to what (clamped to 0..1).
    fn level_target(&self, device: &str, session: &str, params: &Value) -> Result<(Kind, f64)> {
        let slot_id = params["slotId"].as_str().context("slotId required")?;
        let level = params["level"]
            .as_f64()
            .filter(|level| level.is_finite())
            .context("level must be a number from 0 to 1")?;
        let slot = self
            .decks
            .get(device)
            .filter(|d| d.session == session && d.relay)
            .context("slots.show required")?
            .slots
            .values()
            .find(|s| s.context == slot_id)
            .context("unknown slotId")?;
        let kind = Kind::of(&slot.action)
            .filter(|_| {
                slot.controller == "Keypad" && LEVEL_ACTIONS.contains(&slot.action.as_str())
            })
            .context("this slot has no level to set")?;
        Ok((kind, level.clamp(0.0, 1.0)))
    }
    /// A dial event for a first-party slot: acts on the Mac, then asks for a fresh reading.
    pub fn knob_event(&self, kind: Kind, event: &str, data: &Value) -> Result<()> {
        let sink = core_audio();
        let display = mac_brightness();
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
                    if let Err(e) = rotate(kind, ticks, &sink, &display).await {
                        eprintln!("Dial {kind:?}: {e:#}");
                    }
                    POKE.notify_one();
                });
            }
            "dial.down" => {
                tokio::spawn(async move {
                    if let Err(e) = push(kind, &sink).await {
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
    use anyhow::{Context, Result, bail};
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
    pub fn volume() -> Result<VolumeState> {
        let device = output_device()?;
        // A device without a volume control (HDMI, some DACs) cannot be turned: say so.
        let Ok(level) = get::<f32>(device, VIRTUAL_MAIN_VOLUME, OUTPUT) else {
            return Ok(VolumeState {
                level: None,
                muted: false,
            });
        };
        let level = (level as f64).clamp(0.0, 1.0);
        Ok(VolumeState {
            level: Some(level),
            muted: muted(device),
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
    pub fn set_volume(level: f64) -> Result<()> {
        let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
        let device = output_device()?;
        set(device, VIRTUAL_MAIN_VOLUME, OUTPUT, level as f32)?;
        // After the level, so the old one is never heard.
        if muted(device) {
            set(device, MUTE, OUTPUT, 0u32)?;
        }
        Ok(())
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
        let display = builtin_display().context("no built-in display")?;
        write_brightness(display, read_brightness(display)? + delta)
    }
    pub fn set_brightness(level: f64) -> Result<()> {
        let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
        write_brightness(builtin_display().context("no built-in display")?, level)
    }
    fn write_brightness(display: u32, level: f64) -> Result<()> {
        let (_, set) = display_services()?;
        let level = level.clamp(0.0, 1.0);
        if unsafe { set(display, level as f32) } != 0 {
            bail!("the display refused the new brightness");
        }
        Ok(())
    }
}

#[cfg(windows)]
#[path = "knobs_win.rs"]
mod mac;

#[cfg(not(any(target_os = "macos", windows)))]
mod mac {
    use super::{Reading, VolumeState};
    use anyhow::{Result, bail};
    pub fn volume() -> Result<VolumeState> {
        bail!("macOS required")
    }
    pub fn step_volume(_: f64) -> Result<()> {
        bail!("macOS required")
    }
    pub fn set_volume(_: f64) -> Result<()> {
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
    pub fn set_brightness(_: f64) -> Result<()> {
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
        let sink = core_audio();
        let display = mac_brightness();
        for kind in [Kind::Volume, Kind::Brightness, Kind::Scrub] {
            println!("{kind:?}: {:?}", sample(kind, &sink, &display).await);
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
    fn the_volume_action_declares_the_keypad_controller_next_to_its_dial() {
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.volume"),
            &["Encoder", "Keypad"]
        );
        // the catalogue the phone reads says so too
        let volume = crate::computer::info()["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == "com.duodeck.computer.volume")
            .unwrap()
            .clone();
        assert_eq!(volume["controllers"], json!(["Encoder", "Keypad"]));
        // the other dials stay dial-only, plain keys stay keys
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.scrub"),
            &["Encoder"]
        );
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.media"),
            &["Keypad"]
        );
    }

    #[test]
    fn the_brightness_action_declares_the_keypad_controller_next_to_its_dial() {
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.brightness"),
            &["Encoder", "Keypad"]
        );
        // the catalogue the phone reads says so too
        let brightness = crate::computer::info()["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == "com.duodeck.computer.brightness")
            .unwrap()
            .clone();
        assert_eq!(brightness["controllers"], json!(["Encoder", "Keypad"]));
        // scrub stays dial-only, plain keys stay keys
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.scrub"),
            &["Encoder"]
        );
        assert_eq!(
            crate::computer::controllers("com.duodeck.computer.media"),
            &["Keypad"]
        );
    }

    #[test]
    fn volume_mode_is_mute_up_or_down_and_defaults_to_mute() {
        assert_eq!(volume_mode(&json!({})).unwrap(), VolumeMode::Mute);
        assert_eq!(
            volume_mode(&json!({"mode":null})).unwrap(),
            VolumeMode::Mute
        );
        assert_eq!(
            volume_mode(&json!({"mode":"mute"})).unwrap(),
            VolumeMode::Mute
        );
        assert_eq!(volume_mode(&json!({"mode":"up"})).unwrap(), VolumeMode::Up);
        assert_eq!(
            volume_mode(&json!({"mode":"down"})).unwrap(),
            VolumeMode::Down
        );
        for bad in [
            json!({"mode":"sideways"}),
            json!({"mode":""}),
            json!({"mode":3}),
            json!({"mode":["up"]}),
        ] {
            assert!(volume_mode(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn brightness_mode_is_up_or_down_and_defaults_to_up() {
        assert_eq!(brightness_mode(&json!({})).unwrap(), BrightnessMode::Up);
        assert_eq!(
            brightness_mode(&json!({"mode":null})).unwrap(),
            BrightnessMode::Up
        );
        assert_eq!(
            brightness_mode(&json!({"mode":"up"})).unwrap(),
            BrightnessMode::Up
        );
        assert_eq!(
            brightness_mode(&json!({"mode":"down"})).unwrap(),
            BrightnessMode::Down
        );
        // `mute` is the volume key's mode, not a brightness one; anything else is refused too.
        for bad in [
            json!({"mode":"mute"}),
            json!({"mode":"sideways"}),
            json!({"mode":""}),
            json!({"mode":3}),
            json!({"mode":["up"]}),
        ] {
            assert!(brightness_mode(&bad).is_err(), "{bad}");
        }
    }

    /// A volume state reaches the dial as the exact text it has always shown.
    #[test]
    fn volume_states_read_the_same_as_before() {
        assert_eq!(
            volume_reading(&VolumeState {
                level: Some(0.62),
                muted: false
            }),
            Reading {
                value: "62%".into(),
                level: Some(0.62)
            }
        );
        assert_eq!(
            volume_reading(&VolumeState {
                level: Some(0.62),
                muted: true
            }),
            Reading {
                value: "Muted".into(),
                level: Some(0.0)
            }
        );
        assert_eq!(
            volume_reading(&VolumeState {
                level: None,
                muted: false
            }),
            Reading::none("No volume control")
        );
        assert_eq!(
            volume_value(&VolumeState {
                level: Some(0.5),
                muted: true
            }),
            json!({"kind":"volume","muted":true,"percent":50})
        );
        assert_eq!(
            volume_value(&VolumeState {
                level: None,
                muted: false
            }),
            json!({"kind":"volume","muted":false,"percent":null})
        );
    }

    // ---- the fake sink and the visible-slot sampler ----------------------------------------------------------

    /// A fake that mirrors the Core Audio rules: turning up from muted only unmutes; down also lowers.
    struct FakeSink(std::sync::Mutex<(f64, bool)>);
    impl FakeSink {
        fn new(level: f64, muted: bool) -> Self {
            FakeSink(std::sync::Mutex::new((level, muted)))
        }
        fn state(&self) -> (f64, bool) {
            *self.0.lock().unwrap()
        }
    }
    impl AudioSink for FakeSink {
        fn volume(&self) -> Result<VolumeState> {
            let (level, muted) = self.state();
            Ok(VolumeState {
                level: Some(level),
                muted,
            })
        }
        fn step_volume(&self, delta: f64) -> Result<()> {
            let mut state = self.0.lock().unwrap();
            if state.1 {
                state.1 = false;
                if delta > 0.0 {
                    return Ok(());
                }
            }
            state.0 = (state.0 + delta).clamp(0.0, 1.0);
            Ok(())
        }
        fn set_volume(&self, level: f64) -> Result<()> {
            *self.0.lock().unwrap() = (level, false);
            Ok(())
        }
        fn toggle_mute(&self) -> Result<()> {
            self.0.lock().unwrap().1 ^= true;
            Ok(())
        }
    }

    /// Shows keys of one first-party dial action on one phone; `(id, mode)` with `mode: None` for the default.
    fn show_knob_keys(
        host: &mut Host,
        action: &str,
        keys: &[(&str, Option<&str>)],
    ) -> tokio::sync::mpsc::UnboundedReceiver<Value> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let slots: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(position, (id, mode))| {
                let mut settings = json!({});
                if let Some(mode) = mode {
                    settings["mode"] = json!(mode);
                }
                json!({"slotId":id,"position":position,"controller":"Keypad",
                    "action":format!("com.duodeck.computer.{action}"),"settings":settings,"state":0})
            })
            .collect();
        host.show_slots(
            "phone",
            "s",
            "Phone",
            tx,
            &json!({"geometry":{"rows":1,"columns":keys.len(),"dials":0,"strip":false},"slots":slots}),
            json!(1),
        )
        .unwrap();
        rx
    }

    /// Collects faces as they arrive: the sampler's apply order is not fixed, so a render for one key
    /// must not be lost while a test waits for another.
    #[derive(Default)]
    struct Faces(std::collections::HashMap<String, Value>);
    impl Faces {
        /// Waits for the next face of `slot_id`, keeping the others for their own waits.
        async fn face(
            &mut self,
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
            slot_id: &str,
        ) -> Value {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(face) = self.0.remove(slot_id) {
                    return face;
                }
                let msg = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .expect("no face rendered")
                    .unwrap();
                if msg["type"] == "slot.render"
                    && let Some(value) = msg["data"].get("value").cloned()
                    && let Some(id) = msg["data"]["slotId"].as_str()
                {
                    self.0.insert(id.to_owned(), value);
                }
            }
        }
        /// Waits until `slot_id`'s face shows `percent`; intermediate faces are skipped.
        async fn until_percent(
            &mut self,
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
            slot_id: &str,
            percent: i64,
        ) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let face = self.face(rx, slot_id).await;
                if face["percent"] == json!(percent) {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "face never showed {percent} %: {face}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_mute_key_toggles_mute_and_its_face_follows() {
        let (_dir, host) = crate::tests::fixture();
        let sink: Arc<FakeSink> = Arc::new(FakeSink::new(0.5, false));
        // no brightness slot is visible, so the sampler never reads the display fake.
        let display: Arc<FakeBrightness> = Arc::new(FakeBrightness::new(0.5));
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone(), sink.clone(), display));
        let mut rx = {
            let mut host = shared.lock().await;
            show_knob_keys(&mut host, "volume", &[("mute", None)])
        };
        let mut faces = Faces::default();
        // The face shows the live state at once: 50 %, not muted.
        let face = faces.face(&mut rx, "mute").await;
        assert_eq!(face, json!({"kind":"volume","muted":false,"percent":50}));
        // A press of the default mode (absent setting = mute) flips mute through the fake sink.
        let mode = volume_mode(&json!({})).unwrap();
        press_volume(mode, sink.clone()).await.unwrap();
        assert!(sink.state().1);
        let face = faces.face(&mut rx, "mute").await;
        assert_eq!(face, json!({"kind":"volume","muted":true,"percent":50}));
        // And back: the face says unmuted again.
        press_volume(mode, sink.clone()).await.unwrap();
        assert!(!sink.state().1);
        let face = faces.face(&mut rx, "mute").await;
        assert_eq!(face["muted"], false);
        sampler.abort();
    }

    #[tokio::test]
    async fn up_and_down_keys_step_five_percent_and_the_face_shows_the_level() {
        let (_dir, host) = crate::tests::fixture();
        let sink: Arc<FakeSink> = Arc::new(FakeSink::new(0.5, false));
        let display: Arc<FakeBrightness> = Arc::new(FakeBrightness::new(0.5));
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone(), sink.clone(), display));
        let mut rx = {
            let mut host = shared.lock().await;
            show_knob_keys(
                &mut host,
                "volume",
                &[("up", Some("up")), ("down", Some("down"))],
            )
        };
        let mut faces = Faces::default();
        // Every key's face shows the level: 50 %.
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(50));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(50));
        // Each up press raises the level by exactly 5 % through the fake sink.
        press_volume(VolumeMode::Up, sink.clone()).await.unwrap();
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(55));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(55));
        press_volume(VolumeMode::Up, sink.clone()).await.unwrap();
        assert_eq!((sink.state().0 * 100.0).round(), 60.0);
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(60));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(60));
        // And a down press lowers it again; the ends clamp.
        press_volume(VolumeMode::Down, sink.clone()).await.unwrap();
        assert_eq!((sink.state().0 * 100.0).round(), 55.0);
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(55));
        for _ in 0..12 {
            press_volume(VolumeMode::Down, sink.clone()).await.unwrap();
        }
        assert_eq!(sink.state().0, 0.0);
        faces.until_percent(&mut rx, "up", 0).await;
        sampler.abort();
    }

    // ---- brightness: the fake backend and the keys ----------------------------------------------------------

    /// A fake that mirrors the DisplayServices rules: the level clamps to 0..1.
    struct FakeBrightness(std::sync::Mutex<f64>);
    impl FakeBrightness {
        fn new(level: f64) -> Self {
            FakeBrightness(std::sync::Mutex::new(level))
        }
        fn level(&self) -> f64 {
            *self.0.lock().unwrap()
        }
    }
    impl BrightnessBackend for FakeBrightness {
        fn brightness(&self) -> Result<Reading> {
            let level = self.level();
            Ok(Reading {
                value: percent(level),
                level: Some(level),
            })
        }
        fn step_brightness(&self, delta: f64) -> Result<()> {
            let mut level = self.0.lock().unwrap();
            *level = (*level + delta).clamp(0.0, 1.0);
            Ok(())
        }
        fn set_brightness(&self, level: f64) -> Result<()> {
            *self.0.lock().unwrap() = level;
            Ok(())
        }
    }

    /// The dial path is exactly as before behind the seam: a detent still steps 5 %, and a read is
    /// the same text the dial has always shown.
    #[tokio::test]
    async fn the_brightness_dial_still_steps_five_percent_per_detent_through_the_backend() {
        let sink: Arc<dyn AudioSink> = Arc::new(FakeSink::new(0.5, false));
        let display: Arc<dyn BrightnessBackend> = Arc::new(FakeBrightness::new(0.5));
        let level =
            |backend: &Arc<dyn BrightnessBackend>| backend.brightness().unwrap().level.unwrap();
        rotate(Kind::Brightness, 2, &sink, &display).await.unwrap();
        assert_eq!(level(&display), 0.6);
        rotate(Kind::Brightness, -6, &sink, &display).await.unwrap();
        assert_eq!(level(&display), 0.3);
        assert_eq!(
            display.brightness().unwrap(),
            Reading {
                value: "30%".into(),
                level: Some(0.3)
            }
        );
        // a face carries no percentage when the level could not be read
        assert_eq!(
            brightness_value(&Reading::none("No built-in display")),
            json!({"kind":"brightness","percent":null})
        );
    }

    #[tokio::test]
    async fn up_and_down_brightness_keys_step_a_sixteenth_per_press_and_the_face_shows_the_level() {
        let (_dir, host) = crate::tests::fixture();
        let sink: Arc<FakeSink> = Arc::new(FakeSink::new(0.5, false));
        let display: Arc<FakeBrightness> = Arc::new(FakeBrightness::new(0.5));
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone(), sink.clone(), display.clone()));
        let mut rx = {
            let mut host = shared.lock().await;
            show_knob_keys(
                &mut host,
                "brightness",
                &[("up", Some("up")), ("down", Some("down"))],
            )
        };
        let mut faces = Faces::default();
        // Every key's face shows the level: 50 %.
        assert_eq!(
            faces.face(&mut rx, "up").await,
            json!({"kind":"brightness","percent":50})
        );
        assert_eq!(
            faces.face(&mut rx, "down").await,
            json!({"kind":"brightness","percent":50})
        );
        // Each up press raises the level by exactly 6.25 % through the fake backend.
        press_brightness(BrightnessMode::Up, display.clone())
            .await
            .unwrap();
        assert_eq!(display.level(), 0.5625);
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(56));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(56));
        press_brightness(BrightnessMode::Up, display.clone())
            .await
            .unwrap();
        assert_eq!(display.level(), 0.625);
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(63));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(63));
        // And a down press lowers it again; the ends clamp.
        press_brightness(BrightnessMode::Down, display.clone())
            .await
            .unwrap();
        assert_eq!(display.level(), 0.5625);
        assert_eq!(faces.face(&mut rx, "up").await["percent"], json!(56));
        assert_eq!(faces.face(&mut rx, "down").await["percent"], json!(56));
        for _ in 0..12 {
            press_brightness(BrightnessMode::Down, display.clone())
                .await
                .unwrap();
        }
        assert_eq!(display.level(), 0.0);
        faces.until_percent(&mut rx, "up", 0).await;
        // And back up: the top clamps too.
        for _ in 0..20 {
            press_brightness(BrightnessMode::Up, display.clone())
                .await
                .unwrap();
        }
        assert_eq!(display.level(), 1.0);
        faces.until_percent(&mut rx, "up", 100).await;
        sampler.abort();
    }

    // ---- slot.level ------------------------------------------------------------------------------------------

    #[test]
    fn slot_level_takes_a_number_for_a_visible_volume_or_brightness_key_and_clamps_it() {
        let (_dir, mut host) = crate::tests::fixture();
        let target = |host: &Host, session: &str, params: Value| {
            host.level_target("phone", session, &params)
                .map_err(|e| e.to_string())
        };
        let at = |slot: &str, level: Value| json!({"slotId":slot,"level":level});
        assert_eq!(
            target(&host, "s", at("v", json!(0.5))),
            Err("slots.show required".into())
        );
        // The old modes are the press's business: their keys have a level like any other.
        let _rx = show_knob_keys(&mut host, "volume", &[("v", None), ("up", Some("up"))]);
        for (sent, set) in [(0.62, 0.62), (0.0, 0.0), (1.7, 1.0), (-3.0, 0.0)] {
            assert_eq!(
                target(&host, "s", at("v", json!(sent))),
                Ok((Kind::Volume, set))
            );
        }
        assert_eq!(
            target(&host, "s", at("up", json!(1))),
            Ok((Kind::Volume, 1.0))
        );
        for bad in [
            json!(null),
            json!("0.5"),
            json!(true),
            json!([0.5]),
            json!({}),
        ] {
            assert_eq!(
                target(&host, "s", at("v", bad)),
                Err("level must be a number from 0 to 1".into())
            );
        }
        assert_eq!(
            target(&host, "s", json!({"level":0.5})),
            Err("slotId required".into())
        );
        assert_eq!(
            target(&host, "s", at("gone", json!(0.5))),
            Err("unknown slotId".into())
        );
        // Another session of the same phone does not own these slots.
        assert!(target(&host, "other", at("v", json!(0.5))).is_err());
        let _rx = show_knob_keys(&mut host, "brightness", &[("b", None)]);
        assert_eq!(
            target(&host, "s", at("b", json!(0.3))),
            Ok((Kind::Brightness, 0.3))
        );
        assert_eq!(
            target(&host, "s", at("v", json!(0.5))),
            Err("unknown slotId".into())
        );
        let _rx = show_knob_keys(&mut host, "cpu", &[("cpu", None)]);
        assert_eq!(
            target(&host, "s", at("cpu", json!(0.5))),
            Err("this slot has no level to set".into())
        );
    }

    #[test]
    fn slot_level_is_for_keys_and_a_dial_keeps_its_own_events() {
        let (_dir, mut host) = crate::tests::fixture();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        host.show_slots(
            "phone",
            "s",
            "Phone",
            tx,
            &json!({"geometry":{"rows":1,"columns":1,"dials":1,"strip":false},"slots":[
                {"slotId":"dial","position":0,"controller":"Encoder",
                 "action":"com.duodeck.computer.volume","settings":{},"state":0}]}),
            json!(1),
        )
        .unwrap();
        assert!(
            host.level_target("phone", "s", &json!({"slotId":"dial","level":0.5}))
                .is_err()
        );
    }

    /// Setting the level unmutes; a press then mutes and keeps the level, which the face still reports.
    #[tokio::test]
    async fn a_set_level_unmutes_and_the_face_follows() {
        let (_dir, host) = crate::tests::fixture();
        let sink: Arc<FakeSink> = Arc::new(FakeSink::new(0.5, true));
        let display: Arc<FakeBrightness> = Arc::new(FakeBrightness::new(0.5));
        let shared = Arc::new(tokio::sync::Mutex::new(host));
        let sampler = tokio::spawn(run(shared.clone(), sink.clone(), display.clone()));
        let mut rx = {
            let mut host = shared.lock().await;
            show_knob_keys(&mut host, "volume", &[("v", None)])
        };
        let mut faces = Faces::default();
        assert_eq!(
            faces.face(&mut rx, "v").await,
            json!({"kind":"volume","muted":true,"percent":50})
        );
        let writes = Arc::new(LevelWrites::default());
        writes.set(Kind::Volume, 0.8, sink.clone(), display.clone());
        assert_eq!(
            faces.face(&mut rx, "v").await,
            json!({"kind":"volume","muted":false,"percent":80})
        );
        press_volume(VolumeMode::Mute, sink.clone()).await.unwrap();
        assert_eq!(
            faces.face(&mut rx, "v").await,
            json!({"kind":"volume","muted":true,"percent":80})
        );
        sampler.abort();
    }

    /// A display that takes its time: the first write waits until the test lets it go.
    struct SlowDisplay {
        written: Mutex<Vec<f64>>,
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl BrightnessBackend for SlowDisplay {
        fn brightness(&self) -> Result<Reading> {
            Ok(Reading::none("–"))
        }
        fn step_brightness(&self, _: f64) -> Result<()> {
            Ok(())
        }
        fn set_brightness(&self, level: f64) -> Result<()> {
            let mut written = self.written.lock().unwrap();
            written.push(level);
            if written.len() == 1 {
                drop(written);
                let _ = self.gate.lock().unwrap().recv();
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_fast_drag_never_queues_and_its_last_level_is_written() {
        let (open, gate) = std::sync::mpsc::channel();
        let display = Arc::new(SlowDisplay {
            written: Mutex::default(),
            gate: Mutex::new(gate),
        });
        let sink: Arc<FakeSink> = Arc::new(FakeSink::new(0.5, false));
        let writes = Arc::new(LevelWrites::default());
        let until = async |what: &dyn Fn() -> bool| {
            tokio::time::timeout(Duration::from_secs(3), async {
                while !what() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("never happened");
        };
        writes.set(Kind::Brightness, 0.01, sink.clone(), display.clone());
        until(&|| display.written.lock().unwrap().len() == 1).await;
        for i in 2..=90 {
            writes.set(
                Kind::Brightness,
                i as f64 / 100.0,
                sink.clone(),
                display.clone(),
            );
        }
        open.send(()).unwrap();
        until(&|| writes.lock().is_empty()).await;
        assert_eq!(*display.written.lock().unwrap(), [0.01, 0.9]);
        // With the writer gone, the next drag starts a new one.
        writes.set(Kind::Brightness, 0.2, sink.clone(), display.clone());
        until(&|| writes.lock().is_empty()).await;
        assert_eq!(*display.written.lock().unwrap(), [0.01, 0.9, 0.2]);
    }
}
