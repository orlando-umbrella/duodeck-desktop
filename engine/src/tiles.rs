//! Live values for first-party keypad tiles: whole-machine CPU use, memory, disk, battery and network, and the current track.
//!
//! A tile's value is sampled **only while a phone shows the slot** (`slots.show` is the visible set). With
//! none visible the sampler task sleeps on a `Notify` and does no work at all: no timer, no Mach call, no
//! `osascript`. A `slots.show` that adds a tile wakes it, and the new tile gets a render at once.
//!
//! The system is read through a [`Source`], so tests inject a fake instead of Mach and `osascript`.
// The macOS readers and their parsers are not used on Windows (`tiles_win.rs` replaces them).
#![cfg_attr(windows, allow(dead_code))]
use crate::host::Host;
use anyhow::Result;
#[cfg(not(windows))]
use anyhow::bail;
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
    Memory,
    Disk,
    Battery,
    Network,
    NowPlaying,
    Appearance,
    Gpu,
    BtBattery,
    Wifi,
    Ip,
    Thermal,
    KeepAwake,
    Tailscale,
    AudioLevel,
}
impl Kind {
    pub fn of(action: &str) -> Option<Kind> {
        match action
            .strip_prefix(crate::computer::PLUGIN_ID)?
            .strip_prefix('.')?
        {
            "cpu" => Some(Kind::Cpu),
            "memory" => Some(Kind::Memory),
            "disk" => Some(Kind::Disk),
            "battery" => Some(Kind::Battery),
            "network" => Some(Kind::Network),
            "now-playing" => Some(Kind::NowPlaying),
            "appearance" => Some(Kind::Appearance),
            "gpu" => Some(Kind::Gpu),
            "bt-battery" => Some(Kind::BtBattery),
            "wifi" => Some(Kind::Wifi),
            "ip" => Some(Kind::Ip),
            "thermal" => Some(Kind::Thermal),
            "keep-awake" => Some(Kind::KeepAwake),
            "tailscale" => Some(Kind::Tailscale),
            "audio-level" => Some(Kind::AudioLevel),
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

/// Memory in use and installed, in bytes.
pub type Memory = (u64, u64);
/// Disk size and space still available, in bytes.
pub type Disk = (u64, u64);
/// Battery charge (0..100) and whether the Mac is on mains power. `None` charge = this Mac has no battery.
pub type Battery = (Option<f64>, bool);
/// Bytes received and sent over the Mac's own network interfaces since boot.
pub type NetBytes = (u64, u64);

/// A share of `whole` (0..100, one decimal); 0 for an empty whole.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    ((part as f64 / whole as f64 * 1000.0).round() / 10.0).clamp(0.0, 100.0)
}

/// Memory in use from `vm_stat` and the installed size: active + wired + compressed pages. (Cached files and
/// inactive pages are free to reclaim, so they are not "in use"; this is close to Activity Monitor's figure.)
pub fn parse_vm_stat(output: &str, total: u64) -> Option<Memory> {
    let page = output
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .filter(|p| *p > 0)?;
    let pages = |label: &str| -> Option<u64> {
        output
            .lines()
            .find_map(|l| l.trim().strip_prefix(label))?
            .trim_start_matches(':')
            .trim()
            .trim_end_matches('.')
            .parse()
            .ok()
    };
    let used = pages("Pages active")?
        .checked_add(pages("Pages wired down")?)?
        .checked_add(pages("Pages occupied by compressor").unwrap_or(0))?
        .checked_mul(page)?;
    (total > 0).then_some((used.min(total), total))
}

/// Size and free space of the data volume from `df -k`. The container is shared by the APFS volumes, so "available"
/// is the space still free for everything and the used share is what is not available.
pub fn parse_df(output: &str) -> Option<Disk> {
    let line = output.lines().nth(1)?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    let blocks: u64 = fields.get(1)?.parse().ok()?;
    let available: u64 = fields.get(3)?.parse().ok()?;
    let total = blocks.checked_mul(1024)?;
    (total > 0).then_some((total, available.saturating_mul(1024).min(total)))
}

/// Charge and power source from `pmset -g batt`. A Mac with no battery prints only the power-source line.
pub fn parse_pmset(output: &str) -> Option<Battery> {
    let on_mains = output.lines().next()?.contains("AC Power");
    let charge = output
        .lines()
        .find(|l| l.contains("InternalBattery"))
        .and_then(|l| {
            let before = l.split('%').next()?;
            if before.len() == l.len() {
                return None;
            }
            let reversed: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let digits: String = reversed.chars().rev().collect();
            digits.parse::<f64>().ok().map(|n| n.clamp(0.0, 100.0))
        });
    Some((charge, on_mains))
}

/// Bytes in and out over the physical interfaces (`en*`) from `netstat -ibn`. Only the `<Link#n>` row of an interface
/// carries its totals (the address rows repeat the same interface); the columns are counted from the right because the
/// address column can be empty.
pub fn parse_netstat(output: &str) -> Option<NetBytes> {
    let (mut received, mut sent, mut seen) = (0u64, 0u64, false);
    for line in output.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 || !fields[0].starts_with("en") || !fields[2].starts_with("<Link#") {
            continue;
        }
        let from_right = |n: usize| fields[fields.len() - n].parse::<u64>().ok();
        if let (Some(i), Some(o)) = (from_right(5), from_right(2)) {
            received = received.saturating_add(i);
            sent = sent.saturating_add(o);
            seen = true;
        }
    }
    seen.then_some((received, sent))
}

/// Bytes per second between two counter readings taken `seconds` apart (a counter that went backwards counts as 0).
pub fn rate(previous: u64, now: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    (now.saturating_sub(previous) as f64 / seconds).round()
}

pub fn memory_value(memory: Option<Memory>) -> Value {
    match memory {
        Some((used, total)) => {
            json!({"kind":"memory","percent":share(used, total),"usedBytes":used,"totalBytes":total})
        }
        None => json!({"kind":"memory","percent":null}),
    }
}
pub fn disk_value(disk: Option<Disk>) -> Value {
    match disk {
        Some((total, available)) => {
            json!({"kind":"disk","percent":share(total.saturating_sub(available), total),
            "freeBytes":available,"totalBytes":total})
        }
        None => json!({"kind":"disk","percent":null}),
    }
}
pub fn battery_value(battery: Option<Battery>) -> Value {
    let (percent, charging) = battery.unwrap_or((None, false));
    json!({"kind":"battery","percent":percent,"charging":charging})
}
pub fn network_value(down: f64, up: f64) -> Value {
    json!({"kind":"network","downBps":down,"upBps":up})
}
/// The Mac's appearance as a tile value; `dark` is the current interface style.
pub fn appearance_value(dark: bool) -> Value {
    json!({"kind":"appearance","mode": if dark {"dark"} else {"light"}})
}

/// Windows GPU utilization (%) as a declared live face.
pub fn gpu_value(percent: Option<f64>) -> Value {
    match percent {
        Some(p) => {
            let clamped = p.clamp(0.0, 100.0).round() as u64;
            json!({"kind":"declared","live":"level","value":clamped,"number":clamped.to_string(),"unit":"%","detail":"GPU"})
        }
        None => json!({"kind":"declared","live":"text","text":"GPU","detail":"Unavailable"}),
    }
}

/// Bluetooth peripheral `(name, percent)` as a native level tile (or text when none connected).
pub fn bt_battery_value(device: Option<(String, u8)>) -> Value {
    match device {
        Some((name, percent)) => {
            json!({"kind":"level","percent":f64::from(percent.min(100)),"charging":false,"label":name,"icon":"bluetooth"})
        }
        None => json!({"kind":"declared","live":"text","text":"Bluetooth","detail":"No battery"}),
    }
}

/// Wi-Fi `(ssid, signal_percent)` as a declared live face.
pub fn wifi_value(wifi: Option<(String, Option<u8>)>) -> Value {
    match wifi {
        Some((ssid, Some(sig))) => {
            let short: String = ssid.chars().take(32).collect();
            json!({"kind":"declared","live":"text","text":short,"number":sig.min(100).to_string(),"unit":"%","detail":short,"glyph":"wifi-high"})
        }
        Some((ssid, None)) => {
            let short: String = ssid.chars().take(32).collect();
            json!({"kind":"declared","live":"text","text":short,"detail":"Wi-Fi","glyph":"wifi-high"})
        }
        None => {
            json!({"kind":"declared","live":"text","text":"Off","detail":"No Wi-Fi","glyph":"wifi-slash"})
        }
    }
}

/// Local IP address as a declared live face.
pub fn ip_value(ip: Option<String>) -> Value {
    match ip {
        Some(addr) => {
            let short: String = addr.chars().take(32).collect();
            json!({"kind":"declared","live":"text","text":short,"detail":"Tap to copy","glyph":"globe"})
        }
        None => {
            json!({"kind":"declared","live":"text","text":"Offline","detail":"No IP","glyph":"globe"})
        }
    }
}

/// Thermal state and Low Power / Battery Saver flag as a declared live face.
pub fn thermal_value(info: Option<(String, bool)>) -> Value {
    match info {
        Some((state, low_power)) => {
            let detail = if low_power {
                "Low Power"
            } else {
                "Normal power"
            };
            let cap = if state == "Serious" || state == "Critical" || low_power {
                "accent"
            } else {
                "charcoal"
            };
            json!({"kind":"declared","live":"text","text":state,"detail":detail,"glyph":"thermometer","cap":cap})
        }
        None => {
            json!({"kind":"declared","live":"text","text":"Thermal","detail":"Unavailable","glyph":"thermometer"})
        }
    }
}

/// Windows Keep Awake state as a declared on/off live face.
/// Tailscale as an on/off face: connected, and through which exit node. `None`: not installed or not running.
pub fn tailscale_value(state: Option<(bool, Option<String>)>) -> Value {
    match state {
        Some((on, exit)) => {
            let detail = match (on, exit) {
                (false, _) => "Off".to_owned(),
                (true, Some(node)) => format!("Exit: {node}"),
                (true, None) => "Connected".to_owned(),
            };
            json!({"kind":"declared","live":"onoff","on":on,"detail":detail,"glyph":"wifi-high"})
        }
        None => {
            json!({"kind":"declared","live":"text","text":"Tailscale","detail":"Unavailable","glyph":"wifi-high"})
        }
    }
}

/// Reads `tailscale status --json`: whether the backend runs, and the host name of the exit node in use.
pub fn parse_tailscale(output: &str) -> Option<(bool, Option<String>)> {
    let v: Value = serde_json::from_str(output).ok()?;
    let on = v["BackendState"].as_str()? == "Running";
    let exit = v["Peer"].as_object().and_then(|peers| {
        peers
            .values()
            .find(|p| p["ExitNode"] == true)
            .and_then(|p| p["HostName"].as_str().map(str::to_owned))
    });
    Some((on, exit))
}

pub fn keep_awake_value(active: bool, remaining_secs: Option<u64>) -> Value {
    let detail = crate::builtins::system::keep_awake::format_remaining(active, remaining_secs);
    json!({"kind":"declared","live":"onoff","on":active,"detail":detail,"glyph":"coffee"})
}

/// Parses `system_profiler SPAirPortDataType` output into `(ssid, signal_percent)`.
pub fn parse_mac_wifi(output: &str) -> Option<(String, Option<u8>)> {
    let mut in_current = false;
    let mut ssid: Option<String> = None;
    let mut signal: Option<u8> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed == "Current Network Information:" {
            in_current = true;
            continue;
        }
        if !in_current {
            continue;
        }
        if ssid.is_none() {
            if let Some(name) = trimmed.strip_suffix(':')
                && !name.is_empty()
            {
                ssid = Some(name.to_owned());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Signal / Noise:")
            && let Some(dbm_str) = rest.split("dBm").next()
            && let Ok(dbm) = dbm_str.trim().parse::<i32>()
        {
            // Map RSSI (-90..-40 dBm) roughly to 0..100%.
            let pct = ((dbm + 90).clamp(0, 50) * 2) as u8;
            signal = Some(pct);
            break;
        }
        if trimmed == "Other Local Wi-Fi Networks:" {
            break;
        }
    }
    ssid.map(|s| (s, signal))
}

/// Parses JXA `NSProcessInfo` thermalState (0..3) and lowPowerModeEnabled ("1"/"0").
pub fn parse_mac_thermal(output: &str) -> Option<(String, bool)> {
    let mut parts = output.trim().split(',');
    let state = match parts.next()?.trim().parse::<u8>().ok()? {
        0 => "Nominal",
        1 => "Fair",
        2 => "Serious",
        3 => "Critical",
        _ => "Unknown",
    };
    let low_power = parts
        .next()
        .is_some_and(|v| v.trim() == "1" || v.trim() == "true");
    Some((state.to_owned(), low_power))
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
    // The Mac scripts name Music or Spotify; Windows reports whichever app owns the media session.
    let player = v["player"].as_str().filter(|p| !p.is_empty())?.to_owned();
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
    /// Memory in use and installed, or `None` when the system refused. The defaults say "no reading" so a source only
    /// implements what it can read.
    fn memory(&self) -> Fut<Option<Memory>> {
        Box::pin(async { None::<Memory> })
    }
    fn disk(&self) -> Fut<Option<Disk>> {
        Box::pin(async { None::<Disk> })
    }
    fn battery(&self) -> Fut<Option<Battery>> {
        Box::pin(async { None::<Battery> })
    }
    fn net_bytes(&self) -> Fut<Option<NetBytes>> {
        Box::pin(async { None::<NetBytes> })
    }
    /// The player to show, or `None` when nothing is open or the system refused.
    fn now_playing(&self) -> Fut<Option<Track>>;
    /// The track's artwork as a `data:` URL; called only when the track changed.
    fn artwork(&self, track: &Track) -> Fut<Option<String>>;
    /// The Mac's appearance (true = dark mode); light when the source cannot read it.
    fn appearance(&self) -> Fut<bool> {
        Box::pin(async { false })
    }
    fn gpu(&self) -> Fut<Option<f64>> {
        Box::pin(async { None })
    }
    fn bt_battery(&self) -> Fut<Option<(String, u8)>> {
        Box::pin(async { None })
    }
    fn wifi(&self) -> Fut<Option<(String, Option<u8>)>> {
        Box::pin(async { None })
    }
    fn ip(&self) -> Fut<Option<String>> {
        Box::pin(async { crate::builtins::system::ip::local_ip() })
    }
    fn thermal(&self) -> Fut<Option<(String, bool)>> {
        Box::pin(async { None })
    }
    /// How loud it is, 0..1: the speakers on Windows, the microphone on macOS.
    fn audio_level(&self) -> Fut<Option<f64>> {
        Box::pin(async { crate::builtins::media::audio_level::peak().await })
    }
    fn keep_awake(&self) -> Fut<(bool, Option<u64>)> {
        Box::pin(async { crate::builtins::system::keep_awake::status() })
    }
    fn tailscale(&self) -> Fut<Option<(bool, Option<String>)>> {
        Box::pin(async { None })
    }
}

/// Reads one kind at a time and remembers what it needs between reads.
pub struct Sampler {
    source: Arc<dyn Source>,
    ticks: Option<Ticks>,
    last_cpu: f64,
    /// The network counters at the last read, and when.
    net: Option<(NetBytes, Instant)>,
    last_net: (f64, f64),
    art: Option<(String, Option<String>)>,
    settle: Duration,
}
impl Sampler {
    pub fn new(source: Arc<dyn Source>, settle: Duration) -> Self {
        Sampler {
            source,
            ticks: None,
            last_cpu: 0.0,
            net: None,
            last_net: (0.0, 0.0),
            art: None,
            settle,
        }
    }
    /// Forget everything tied to the last visible period (the CPU baseline would be stale).
    pub fn reset(&mut self) {
        self.ticks = None;
        self.net = None;
    }
    pub async fn read(&mut self, kind: Kind) -> Value {
        match kind {
            Kind::Cpu => self.read_cpu().await,
            Kind::Memory => memory_value(self.source.memory().await),
            Kind::Disk => disk_value(self.source.disk().await),
            Kind::Battery => battery_value(self.source.battery().await),
            Kind::Network => self.read_network().await,
            Kind::NowPlaying => self.read_now_playing().await,
            Kind::Appearance => appearance_value(self.source.appearance().await),
            Kind::Gpu => gpu_value(self.source.gpu().await),
            Kind::BtBattery => bt_battery_value(self.source.bt_battery().await),
            Kind::Wifi => wifi_value(self.source.wifi().await),
            Kind::Ip => ip_value(self.source.ip().await),
            Kind::Thermal => thermal_value(self.source.thermal().await),
            Kind::Tailscale => tailscale_value(self.source.tailscale().await),
            Kind::AudioLevel => {
                crate::builtins::media::audio_level::level_value(self.source.audio_level().await)
            }
            Kind::KeepAwake => {
                let (active, rem) = self.source.keep_awake().await;
                keep_awake_value(active, rem)
            }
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
    /// Transfer rate since the previous read; the first read of a visible period takes its own baseline first.
    async fn read_network(&mut self) -> Value {
        if self.net.is_none() {
            if let Some(bytes) = self.source.net_bytes().await {
                self.net = Some((bytes, Instant::now()));
            }
            tokio::time::sleep(self.settle).await;
        }
        if let (Some((previous, at)), Some(now)) = (self.net, self.source.net_bytes().await) {
            let seconds = at.elapsed().as_secs_f64();
            if seconds > 0.0 {
                self.last_net = (
                    rate(previous.0, now.0, seconds),
                    rate(previous.1, now.1, seconds),
                );
            }
            self.net = Some((now, Instant::now()));
        }
        network_value(self.last_net.0, self.last_net.1)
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

#[cfg(windows)]
#[path = "tiles_win.rs"]
mod win;
/// The source the engine reads: this computer.
pub fn system_source() -> Arc<dyn Source> {
    #[cfg(windows)]
    {
        Arc::new(win::WinSource::new())
    }
    #[cfg(not(windows))]
    {
        Arc::new(MacSource::new())
    }
}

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
    capture("/usr/bin/osascript", args).await
}

/// Runs one fixed system program with an argument array and returns what it printed; no shell. `None` on any failure.
async fn capture(program: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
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
    fn memory(&self) -> Fut<Option<Memory>> {
        Box::pin(async {
            let total = capture("/usr/sbin/sysctl", &["-n", "hw.memsize"])
                .await?
                .trim()
                .parse::<u64>()
                .ok()?;
            parse_vm_stat(&capture("/usr/bin/vm_stat", &[]).await?, total)
        })
    }
    fn disk(&self) -> Fut<Option<Disk>> {
        Box::pin(async { parse_df(&capture("/bin/df", &["-k", "/"]).await?) })
    }
    fn battery(&self) -> Fut<Option<Battery>> {
        Box::pin(async { parse_pmset(&capture("/usr/bin/pmset", &["-g", "batt"]).await?) })
    }
    fn net_bytes(&self) -> Fut<Option<NetBytes>> {
        // `-n`: without it netstat looks every address up in DNS, which can take longer than `capture` waits.
        Box::pin(async { parse_netstat(&capture("/usr/sbin/netstat", &["-ibn"]).await?) })
    }
    fn now_playing(&self) -> Fut<Option<Track>> {
        Box::pin(async {
            let output = osascript(&["-l", "JavaScript", "-e", PLAYER_SCRIPT, "read"]).await?;
            parse_track(&output)
        })
    }
    fn appearance(&self) -> Fut<bool> {
        // The same fixed command the runner seam builds; a light Mac has no key, so a failed read is light.
        Box::pin(async { crate::computer::appearance(&crate::computer::System).await })
    }
    fn wifi(&self) -> Fut<Option<(String, Option<u8>)>> {
        Box::pin(async {
            let out = capture("/usr/sbin/system_profiler", &["SPAirPortDataType"]).await?;
            parse_mac_wifi(&out)
        })
    }
    fn tailscale(&self) -> Fut<Option<(bool, Option<String>)>> {
        Box::pin(async {
            let cli = crate::builtins::comms_tailscale_cli().ok()?;
            parse_tailscale(&capture(&cli, &["status", "--json"]).await?)
        })
    }
    fn thermal(&self) -> Fut<Option<(String, bool)>> {
        Box::pin(async {
            const SCRIPT: &str = "ObjC.import('Foundation'); const p = $.NSProcessInfo.processInfo; `${p.thermalState},${p.isLowPowerModeEnabled ? 1 : 0}`;";
            let out = osascript(&["-l", "JavaScript", "-e", SCRIPT]).await?;
            parse_mac_thermal(&out)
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
    #[cfg(windows)]
    return crate::input::tap_system(crate::input::SystemKey::PlayPause);
    #[cfg(not(windows))]
    if !cfg!(target_os = "macos") {
        bail!("computer actions require macOS");
    }
    #[cfg(not(windows))]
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
            r#"{"player":"","title":"x"}"#,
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

    struct Counters(std::sync::atomic::AtomicU64);
    impl Source for Counters {
        fn cpu_ticks(&self) -> Option<Ticks> {
            None
        }
        fn now_playing(&self) -> Fut<Option<Track>> {
            Box::pin(async { None::<Track> })
        }
        fn artwork(&self, _: &Track) -> Fut<Option<String>> {
            Box::pin(async { None::<String> })
        }
        fn net_bytes(&self) -> Fut<Option<NetBytes>> {
            let received = self.0.fetch_add(1000, std::sync::atomic::Ordering::SeqCst) + 1000;
            Box::pin(async move { Some((received, 500)) })
        }
    }

    #[tokio::test]
    async fn network_rate_is_measured_between_two_reads() {
        let source = Arc::new(Counters(0.into()));
        let mut sampler = Sampler::new(source, Duration::from_millis(20));
        let value = sampler.read(Kind::Network).await;
        assert_eq!(value["kind"], "network");
        assert!(value["downBps"].as_f64().unwrap() > 0.0, "{value}");
        assert_eq!(value["upBps"], 0.0);
        // hidden and shown again: a new baseline, not a rate over the whole gap
        sampler.reset();
        assert!(sampler.net.is_none());
    }

    #[test]
    fn memory_in_use_is_active_wired_and_compressed_pages() {
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
Pages free:                               20000.\n\
Pages active:                            100000.\n\
Pages inactive:                           90000.\n\
Pages wired down:                         50000.\n\
Pages occupied by compressor:             10000.\n";
        let total = 16 * 1024 * 1024 * 1024;
        // (100000 + 50000 + 10000) pages of 16 KiB
        assert_eq!(parse_vm_stat(out, total), Some((160_000 * 16384, total)));
        let value = memory_value(parse_vm_stat(out, total));
        assert_eq!(value["kind"], "memory");
        assert_eq!(value["percent"], 15.3);
        assert_eq!(value["totalBytes"], total);
        // no compressor line: still a reading; garbage and a missing size: none
        let plain = "Mach Virtual Memory Statistics: (page size of 4096 bytes)\nPages active: 10.\nPages wired down: 5.\n";
        assert_eq!(parse_vm_stat(plain, 1 << 20), Some((15 * 4096, 1 << 20)));
        assert_eq!(parse_vm_stat("nonsense", 1 << 20), None);
        assert_eq!(parse_vm_stat(out, 0), None);
        assert_eq!(memory_value(None)["percent"], Value::Null);
    }

    #[test]
    fn disk_is_what_is_not_available() {
        let out = "Filesystem   1024-blocks      Used Available Capacity iused ifree %iused  Mounted on\n\
/dev/disk3s1s1   488245288  10500000 122061322     8% 400000 1000000    1%   /\n";
        let (total, free) = parse_df(out).unwrap();
        assert_eq!((total, free), (488_245_288 * 1024, 122_061_322 * 1024));
        let value = disk_value(Some((total, free)));
        assert_eq!(value["kind"], "disk");
        assert_eq!(value["percent"], 75.0);
        assert_eq!(value["freeBytes"], free);
        assert_eq!(parse_df("Filesystem\n"), None);
        assert_eq!(parse_df(""), None);
        assert_eq!(disk_value(None)["percent"], Value::Null);
    }

    #[test]
    fn battery_charge_and_power_source() {
        let on_battery = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t87%; discharging; 5:12 remaining present: true\n";
        assert_eq!(parse_pmset(on_battery), Some((Some(87.0), false)));
        let charging = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=4653155)\t100%; charged; 0:00 remaining present: true\n";
        assert_eq!(parse_pmset(charging), Some((Some(100.0), true)));
        // a desktop Mac prints only the source
        assert_eq!(
            parse_pmset("Now drawing from 'AC Power'\n"),
            Some((None, true))
        );
        assert_eq!(parse_pmset(""), None);
        let value = battery_value(parse_pmset(on_battery));
        assert_eq!(value["percent"], 87.0);
        assert_eq!(value["charging"], false);
        assert_eq!(battery_value(Some((None, true)))["percent"], Value::Null);
    }

    #[test]
    fn network_counts_only_the_link_row_of_physical_interfaces() {
        let out = "Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll\n\
lo0        16384 <Link#1>                            5000     0     900000     5000     0     900000     0\n\
lo0        16384 127           127.0.0.1             5000     -     900000     5000     -     900000     -\n\
en0        1500  <Link#6>    aa:bb:cc:dd:ee:ff     80000     0    5000000    60000     0    2000000     0\n\
en0        1500  192.168.1/24  192.168.1.20        80000     -    5000000    60000     -    2000000     -\n\
utun3      1380  <Link#18>                          9000     0    7000000     9000     0    7000000     0\n\
en5        1500  <Link#9>    aa:bb:cc:dd:ee:00      1000     0       1000     1000     0       3000     0\n";
        assert_eq!(parse_netstat(out), Some((5_001_000, 2_003_000)));
        assert_eq!(
            parse_netstat("Name\nlo0 16384 <Link#1> 1 0 2 3 0 4 0\n"),
            None
        );
        assert_eq!(rate(1_000, 3_000, 2.0), 1000.0);
        assert_eq!(rate(5_000, 1_000, 2.0), 0.0); // a counter that went backwards
        assert_eq!(rate(0, 100, 0.0), 0.0);
        let value = network_value(1200.0, 40.0);
        assert_eq!(value["kind"], "network");
        assert_eq!(value["downBps"], 1200.0);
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
    fn tailscale_status_reads_running_and_the_exit_node() {
        let on = r#"{"BackendState":"Running","Peer":{"a":{"HostName":"home","ExitNode":true},"b":{"HostName":"nas","ExitNode":false}}}"#;
        assert_eq!(parse_tailscale(on), Some((true, Some("home".into()))));
        assert_eq!(
            parse_tailscale(r#"{"BackendState":"Stopped"}"#),
            Some((false, None))
        );
        assert_eq!(parse_tailscale("nope"), None);
        assert_eq!(
            tailscale_value(Some((true, Some("home".into()))))["detail"],
            "Exit: home"
        );
        assert_eq!(tailscale_value(Some((false, None)))["on"], false);
    }

    #[test]
    fn mac_wifi_and_thermal_parsers_handle_real_and_empty_outputs() {
        let wifi = "Wi-Fi:\n  Interfaces:\n    en0:\n      Status: Connected\n      Current Network Information:\n        Office5G:\n          PHY Mode: 802.11ax\n          Signal / Noise: -55 dBm / -92 dBm\n";
        assert_eq!(parse_mac_wifi(wifi), Some(("Office5G".into(), Some(70))));
        assert_eq!(parse_mac_wifi("Status: Off\n"), None);
        assert_eq!(wifi_value(Some(("Home".into(), Some(80))))["number"], "80");
        assert_eq!(wifi_value(None)["text"], "Off");

        assert_eq!(parse_mac_thermal("0,0\n"), Some(("Nominal".into(), false)));
        assert_eq!(parse_mac_thermal("2,1\n"), Some(("Serious".into(), true)));
        assert_eq!(parse_mac_thermal("bad"), None);
        assert_eq!(
            thermal_value(Some(("Serious".into(), false)))["cap"],
            "accent"
        );
        assert_eq!(gpu_value(Some(42.4))["number"], "42");
        assert_eq!(
            bt_battery_value(Some(("Mouse".into(), 85)))["percent"],
            85.0
        );
        assert_eq!(ip_value(Some("192.168.1.5".into()))["text"], "192.168.1.5");
        assert_eq!(keep_awake_value(true, Some(900))["on"], true);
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
