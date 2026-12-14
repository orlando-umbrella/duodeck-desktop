//! Live values for first-party keypad tiles: whole-machine CPU use and the current track.
//!
//! A tile's value is sampled **only while a phone shows the slot** (`slots.show` is the visible set). With
//! none visible the sampler task sleeps on a `Notify` and does no work at all: no timer, no Mach call, no
//! `osascript`. A `slots.show` that adds a tile wakes it, and the new tile gets a render at once.
//!
//! The system is read through a [`Source`], so tests inject a fake instead of Mach and `osascript`.
use crate::host::Host;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Notify},
    time::Instant,
};

/// Wakes the sampler: a slot became visible.
pub static WAKE: Notify = Notify::const_new();

/// How often a visible tile is read.
pub const PERIOD: Duration = Duration::from_secs(2);
/// While a track plays, a render is sent at least this often so the phone can re-sync its clock.
const RESYNC: Duration = Duration::from_secs(5);
/// A playhead this far from where it should be (previous position plus elapsed time) is a seek.
const SEEK_TOLERANCE: f64 = 2.5;
/// Largest artwork sent, in bytes.
pub const ART_LIMIT: usize = 256 * 1024;
/// Gap between the baseline and the first CPU reading when a tile has just appeared.
const CPU_SETTLE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Cpu,
    NowPlaying,
}
impl Kind {
    pub fn of(action: &str) -> Option<Kind> {
        match action
            .strip_prefix(crate::computer::PLUGIN_ID)?
            .strip_prefix('.')?
        {
            "cpu" => Some(Kind::Cpu),
            "now-playing" => Some(Kind::NowPlaying),
            _ => None,
        }
    }
}

// ---- pure parts ------------------------------------------------------------------------------------------

/// `host_cpu_load_info` ticks: user, system, idle, nice.
pub type Ticks = [u32; 4];

/// Busy share (0..100, one decimal) between two snapshots. The counters are 32-bit and wrap, so the
/// difference is taken with wrapping subtraction. `None` when no tick passed (nothing to divide by).
pub fn cpu_percent(previous: Ticks, now: Ticks) -> Option<f64> {
    let delta: Vec<u64> = now
        .iter()
        .zip(previous)
        .map(|(n, p)| u64::from(n.wrapping_sub(p)))
        .collect();
    let total: u64 = delta.iter().sum();
    if total == 0 {
        return None;
    }
    let busy = total - delta[2];
    Some(((busy as f64 / total as f64 * 1000.0).round() / 10.0).clamp(0.0, 100.0))
}

/// One reading of the player the script chose.
#[derive(Clone, PartialEq, Debug)]
pub struct Track {
    pub player: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position: f64,
    pub duration: f64,
    pub playing: bool,
    pub id: String,
    pub art_url: Option<String>,
}

/// Parses the read script's output. `{}`, malformed text and a track without a title are all "nothing".
pub fn parse_track(output: &str) -> Option<Track> {
    let v: Value = serde_json::from_str(output.trim()).ok()?;
    let text = |key: &str| v[key].as_str().unwrap_or("").to_owned();
    let player = match v["player"].as_str()? {
        p @ ("Music" | "Spotify") => p.to_owned(),
        _ => return None,
    };
    let title = text("title");
    if title.is_empty() {
        return None;
    }
    let number = |key: &str| v[key].as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    Some(Track {
        id: v["trackId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{player}|{title}|{}|{}", text("artist"), text("album"))),
        player,
        title,
        artist: text("artist"),
        album: text("album"),
        position: number("position").unwrap_or(0.0),
        duration: number("duration").unwrap_or(0.0),
        playing: v["playing"].as_bool().unwrap_or(false),
        art_url: v["artUrl"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned),
    })
}

pub fn cpu_value(percent: f64) -> Value {
    json!({"kind":"cpu","percent":percent})
}
pub fn nothing_value() -> Value {
    json!({"kind":"nowPlaying","playing":false,"title":null})
}
pub fn track_value(track: &Track, art: Option<&str>) -> Value {
    let tenth = |n: f64| (n * 10.0).round() / 10.0;
    json!({"kind":"nowPlaying","player":track.player,"title":track.title,"artist":track.artist,
        "album":track.album,"position":tenth(track.position),"duration":tenth(track.duration),
        "playing":track.playing,"art":art})
}

/// Whether a freshly read value should be sent, given the last one sent and how long ago that was.
/// An unchanged reading sends nothing; a playing track also sends when the playhead jumped (a seek) and
/// every [`RESYNC`] so the phone's own clock cannot drift.
pub fn should_send(sent: Option<&Value>, now: &Value, since: Duration) -> bool {
    let Some(sent) = sent else { return true };
    if now["kind"] == "nowPlaying" && sent["playing"] == true && now["playing"] == true {
        let mut a = sent.clone();
        let mut b = now.clone();
        let (Some(was), Some(is)) = (a["position"].as_f64(), b["position"].as_f64()) else {
            return a != b;
        };
        a["position"] = Value::Null;
        b["position"] = Value::Null;
        return a != b
            || since >= RESYNC
            || (is - (was + since.as_secs_f64())).abs() > SEEK_TOLERANCE;
    }
    sent != now
}

// ---- reading the Mac ---------------------------------------------------------------------------------------

pub type Fut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Where readings come from. The real one is [`MacSource`].
pub trait Source: Send + Sync + 'static {
    fn cpu_ticks(&self) -> Option<Ticks>;
    /// The player to show, or `None` when nothing is open or the system refused.
    fn now_playing(&self) -> Fut<Option<Track>>;
    /// The track's artwork as a `data:` URL; called only when the track changed.
    fn artwork(&self, track: &Track) -> Fut<Option<String>>;
}

/// Reads one kind at a time and remembers what it needs between reads.
pub struct Sampler {
    source: Arc<dyn Source>,
    ticks: Option<Ticks>,
    last_cpu: f64,
    art: Option<(String, Option<String>)>,
    settle: Duration,
}
impl Sampler {
    pub fn new(source: Arc<dyn Source>, settle: Duration) -> Self {
        Sampler {
            source,
            ticks: None,
            last_cpu: 0.0,
            art: None,
            settle,
        }
    }
    /// Forget everything tied to the last visible period (the CPU baseline would be stale).
    pub fn reset(&mut self) {
        self.ticks = None;
    }
    pub async fn read(&mut self, kind: Kind) -> Value {
        match kind {
            Kind::Cpu => self.read_cpu().await,
            Kind::NowPlaying => self.read_now_playing().await,
        }
    }
    async fn read_cpu(&mut self) -> Value {
        if self.ticks.is_none() {
            self.ticks = self.source.cpu_ticks();
            tokio::time::sleep(self.settle).await;
        }
        if let (Some(previous), Some(now)) = (self.ticks, self.source.cpu_ticks()) {
            if let Some(percent) = cpu_percent(previous, now) {
                self.last_cpu = percent;
            }
            self.ticks = Some(now);
        }
        cpu_value(self.last_cpu)
    }
    async fn read_now_playing(&mut self) -> Value {
        let Some(track) = self.source.now_playing().await else {
            return nothing_value();
        };
        if self.art.as_ref().is_none_or(|(id, _)| *id != track.id) {
            let art = self
                .source
                .artwork(&track)
                .await
                .filter(|a| a.len() <= ART_LIMIT * 4 / 3 + 64);
            self.art = Some((track.id.clone(), art));
        }
        track_value(&track, self.art.as_ref().and_then(|(_, a)| a.as_deref()))
    }
}

// ---- the sampler task and its hooks into the host --------------------------------------------------------

impl Host {
    /// The tiles a phone is showing right now: (device, position, kind).
    pub(crate) fn visible_tiles(&self) -> Vec<(String, usize, Kind)> {
        let mut found = Vec::new();
        for (device, deck) in &self.decks {
            if !deck.relay {
                continue;
            }
            for (position, slot) in &deck.slots {
                if slot.plugin == crate::computer::PLUGIN_ID
                    && let Some(kind) = Kind::of(&slot.action)
                {
                    found.push((device.clone(), *position, kind));
                }
            }
        }
        found
    }
    /// Stores a reading as the slot's value and renders it, if it is worth sending. A reading that is not
    /// `fresh` (reused for a tile that just appeared) only fills a slot that has no value yet.
    pub(crate) fn apply_tile(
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
        if Kind::of(&slot.action) != Some(kind) || (!fresh && slot.value.is_some()) {
            return;
        }
        let since = slot.value_at.map_or(Duration::MAX, |at| at.elapsed());
        if !should_send(slot.value.as_ref(), value, since) {
            return;
        }
        slot.value = Some(value.clone());
        slot.value_at = Some(Instant::now().into_std());
        let _ = deck.tx.send(Host::render(deck, position));
    }
}

#[derive(Clone, Copy)]
pub struct Timing {
    pub period: Duration,
    pub settle: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Timing {
            period: PERIOD,
            settle: CPU_SETTLE,
        }
    }
}

/// Runs for the life of the engine; costs nothing while no tile is visible.
pub async fn run(shared: Arc<Mutex<Host>>, source: Arc<dyn Source>, timing: Timing) {
    let mut sampler = Sampler::new(source, timing.settle);
    let mut last: HashMap<Kind, (Instant, Value)> = HashMap::new();
    loop {
        let wanted = shared.lock().await.visible_tiles();
        if wanted.is_empty() {
            sampler.reset();
            last.clear();
            WAKE.notified().await;
            continue;
        }
        let mut kinds: Vec<Kind> = Vec::new();
        for (_, _, kind) in &wanted {
            if !kinds.contains(kind) {
                kinds.push(*kind);
            }
        }
        let mut fresh: Vec<Kind> = Vec::new();
        for kind in &kinds {
            let due = last
                .get(kind)
                .is_none_or(|(at, _)| at.elapsed() >= timing.period);
            if due {
                let value = sampler.read(*kind).await;
                last.insert(*kind, (Instant::now(), value));
                fresh.push(*kind);
            }
        }
        {
            let mut host = shared.lock().await;
            for (device, position, kind) in wanted {
                if let Some((_, value)) = last.get(&kind) {
                    host.apply_tile(&device, position, kind, value, fresh.contains(&kind));
                }
            }
        }
        let wait = kinds
            .iter()
            .filter_map(|k| last.get(k))
            .map(|(at, _)| timing.period.saturating_sub(at.elapsed()))
            .min()
            .unwrap_or(timing.period);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = WAKE.notified() => {}
        }
    }
}

// ---- the real source ---------------------------------------------------------------------------------------

/// One fixed script, two fixed arguments: `read` describes the player to show, `toggle` plays or pauses it.
/// It checks `running()` before anything else, so it never launches a player. Music reports seconds,
/// Spotify milliseconds.
const PLAYER_SCRIPT: &str = r#"
function pick() {
  let best = null;
  for (const name of ['Music', 'Spotify']) {
    try {
      const app = Application(name);
      if (!app.running()) continue;
      const playing = app.playerState() === 'playing';
      const track = app.currentTrack;
      const title = track.name();
      if (!best || (playing && !best.playing)) best = { name, app, track, playing, title };
    } catch (e) {}
  }
  return best;
}
function run(argv) {
  const p = pick();
  if (!p) return '{}';
  if (argv[0] === 'toggle') { p.app.playpause(); return '{}'; }
  const spotify = p.name === 'Spotify';
  const duration = p.track.duration();
  return JSON.stringify({
    player: p.name, title: p.title, artist: p.track.artist(), album: p.track.album(),
    position: p.app.playerPosition(), duration: spotify ? duration / 1000 : duration,
    playing: p.playing,
    trackId: spotify ? p.track.id() : p.track.persistentID(),
    artUrl: spotify ? p.track.artworkUrl() : null });
}
"#;
/// Writes the current Music track's artwork to the file named by the first argument.
const MUSIC_ART_SCRIPT: &[&str] = &[
    "on run argv",
    "set target to item 1 of argv",
    "tell application \"Music\" to set art to raw data of artwork 1 of current track",
    "set handle to open for access (POSIX file target) with write permission",
    "try",
    "set eof handle to 0",
    "write art to handle",
    "end try",
    "close access handle",
    "return \"ok\"",
    "end run",
];

pub struct MacSource {
    http: reqwest::Client,
}
impl MacSource {
    pub fn new() -> Self {
        MacSource {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap_or_default(),
        }
    }
}
impl Default for MacSource {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs the fixed `osascript` program with an argument array; no shell. `None` on any failure
/// (Automation permission refused, no such app, timeout).
async fn osascript(args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("/usr/bin/osascript");
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(4), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `data:` URL for JPEG or PNG bytes within the cap; anything else is no artwork.
pub fn art_data_url(bytes: &[u8]) -> Option<String> {
    use base64::Engine;
    if bytes.is_empty() || bytes.len() > ART_LIMIT {
        return None;
    }
    let mime = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else {
        return None;
    };
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

impl Source for MacSource {
    fn cpu_ticks(&self) -> Option<Ticks> {
        mac_cpu_ticks()
    }
    fn now_playing(&self) -> Fut<Option<Track>> {
        Box::pin(async {
            let output = osascript(&["-l", "JavaScript", "-e", PLAYER_SCRIPT, "read"]).await?;
            parse_track(&output)
        })
    }
    fn artwork(&self, track: &Track) -> Fut<Option<String>> {
        let (player, url, http) = (
            track.player.clone(),
            track.art_url.clone(),
            self.http.clone(),
        );
        Box::pin(async move {
            if player == "Spotify" {
                let response = http.get(url?).send().await.ok()?.error_for_status().ok()?;
                if response
                    .content_length()
                    .is_some_and(|n| n > ART_LIMIT as u64)
                {
                    return None;
                }
                return art_data_url(&response.bytes().await.ok()?);
            }
            let path = std::env::temp_dir().join(format!("duodeck-art-{}", std::process::id()));
            let path_text = path.to_str()?.to_owned();
            let mut args = Vec::new();
            for line in MUSIC_ART_SCRIPT.iter() {
                args.push("-e");
                args.push(*line);
            }
            args.push(&path_text);
            let written = osascript(&args).await;
            let bytes = written.and_then(|_| std::fs::read(&path).ok());
            let _ = std::fs::remove_file(&path);
            art_data_url(&bytes?)
        })
    }
}

#[cfg(target_os = "macos")]
fn mac_cpu_ticks() -> Option<Ticks> {
    use std::sync::OnceLock;
    unsafe extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    }
    const HOST_CPU_LOAD_INFO: i32 = 3;
    // `mach_host_self` hands out a new port right each call; keep one.
    static HOST: OnceLock<u32> = OnceLock::new();
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut info = [0i32; 4];
    let mut count = 4u32;
    let status =
        unsafe { host_statistics(host, HOST_CPU_LOAD_INFO, info.as_mut_ptr(), &mut count) };
    (status == 0 && count == 4).then(|| info.map(|n| n as u32))
}
#[cfg(not(target_os = "macos"))]
fn mac_cpu_ticks() -> Option<Ticks> {
    None
}

/// Play/pause the player the tile is showing.
pub async fn play_pause() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("computer actions require macOS");
    }
    match osascript(&["-l", "JavaScript", "-e", PLAYER_SCRIPT, "toggle"]).await {
        Some(_) => Ok(()),
        None => bail!("scripting the player failed (Automation permission?)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_is_the_busy_share_between_two_snapshots() {
        // user, system, idle, nice: 30 busy of 80 ticks
        let a = [100, 50, 800, 10];
        let b = [120, 60, 850, 10];
        assert_eq!(cpu_percent(a, b), Some(37.5));
        assert_eq!(cpu_percent(a, [100, 50, 900, 10]), Some(0.0));
        assert_eq!(cpu_percent(a, [200, 150, 800, 10]), Some(100.0));
    }
    #[test]
    fn cpu_percent_survives_zero_delta_and_counter_wrap() {
        let a = [1, 2, 3, 4];
        assert_eq!(cpu_percent(a, a), None);
        // user wrapped past u32::MAX: 10 busy ticks, 10 idle ticks
        let before = [u32::MAX - 4, 0, 100, 0];
        let after = [5, 0, 110, 0];
        assert_eq!(cpu_percent(before, after), Some(50.0));
    }

    #[test]
    fn track_output_is_parsed_for_playing_paused_nothing_and_malformed() {
        let playing = r#"{"player":"Music","title":"Song","artist":"A","album":"B","position":83.44,"duration":238,"playing":true,"trackId":"ABC","artUrl":null}"#;
        let t = parse_track(playing).unwrap();
        assert_eq!(
            (t.player.as_str(), t.title.as_str(), t.playing),
            ("Music", "Song", true)
        );
        assert_eq!(t.id, "ABC");
        let value = track_value(&t, Some("data:image/png;base64,AA=="));
        assert_eq!(value["kind"], "nowPlaying");
        assert_eq!(value["position"], 83.4);
        assert_eq!(value["duration"], 238.0);
        assert_eq!(value["art"], "data:image/png;base64,AA==");

        let paused = r#"{"player":"Spotify","title":"Other","artist":"","album":"","position":3,"duration":200.5,"playing":false,"trackId":"spotify:track:1","artUrl":"https://i.scdn.co/image/x"}"#;
        let t = parse_track(paused).unwrap();
        assert!(!t.playing);
        assert_eq!(t.art_url.as_deref(), Some("https://i.scdn.co/image/x"));

        for nothing in [
            "{}",
            "",
            "not json",
            r#"{"player":"Music","title":""}"#,
            r#"{"player":"Evil","title":"x"}"#,
            "[1]",
        ] {
            assert!(parse_track(nothing).is_none(), "{nothing:?}");
        }
        assert_eq!(nothing_value()["title"], Value::Null);
        assert_eq!(nothing_value()["playing"], false);
        // a non-https art URL is dropped
        let http = r#"{"player":"Spotify","title":"x","artUrl":"http://a/b"}"#;
        assert!(parse_track(http).unwrap().art_url.is_none());
    }

    fn playing_at(position: f64) -> Value {
        json!({"kind":"nowPlaying","player":"Music","title":"T","artist":"A","album":"B","position":position,"duration":200.0,"playing":true,"art":null})
    }
    #[test]
    fn unchanged_readings_send_nothing_and_a_playing_track_resyncs_every_five_seconds() {
        let s = Duration::from_secs;
        // first reading always sends
        assert!(should_send(None, &cpu_value(1.0), s(0)));
        assert!(!should_send(Some(&cpu_value(1.0)), &cpu_value(1.0), s(60)));
        assert!(should_send(Some(&cpu_value(1.0)), &cpu_value(1.1), s(2)));
        // playing: the playhead moving on schedule is not a change
        let sent = playing_at(10.0);
        assert!(!should_send(Some(&sent), &playing_at(12.0), s(2)));
        assert!(!should_send(Some(&sent), &playing_at(14.0), s(4)));
        // but 5 s since the last send re-syncs
        assert!(should_send(Some(&sent), &playing_at(15.0), s(5)));
        // a seek, a new title, a pause all send
        assert!(should_send(Some(&sent), &playing_at(60.0), s(2)));
        let mut other = playing_at(12.0);
        other["title"] = json!("U");
        assert!(should_send(Some(&sent), &other, s(2)));
        let mut paused = playing_at(12.0);
        paused["playing"] = json!(false);
        assert!(should_send(Some(&sent), &paused, s(2)));
        // paused and unchanged sends nothing, however long
        assert!(!should_send(Some(&paused), &paused, s(600)));
        // nothing playing stays quiet
        assert!(!should_send(
            Some(&nothing_value()),
            &nothing_value(),
            s(600)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mach_counters_are_readable_and_advance() {
        let a = mac_cpu_ticks().expect("host_statistics");
        std::thread::sleep(Duration::from_millis(200));
        let b = mac_cpu_ticks().unwrap();
        let percent = cpu_percent(a, b).expect("ticks advanced");
        eprintln!("cpu busy over 200 ms: {percent}%");
        assert!((0.0..=100.0).contains(&percent));
    }

    #[test]
    fn artwork_is_sniffed_and_capped() {
        assert!(
            art_data_url(&[0xFF, 0xD8, 0xFF, 0xE0])
                .unwrap()
                .starts_with("data:image/jpeg;base64,")
        );
        assert!(
            art_data_url(&[0x89, b'P', b'N', b'G', 0])
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        assert!(art_data_url(b"GIF89a").is_none());
        assert!(art_data_url(&[]).is_none());
        let mut big = vec![0xFF, 0xD8, 0xFF];
        big.resize(ART_LIMIT + 1, 0);
        assert!(art_data_url(&big).is_none());
    }
}
