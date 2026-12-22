//! Live tile readings on Windows: Win32 counters for CPU, memory, disk, battery and network, and the system media
//! controls (what the volume flyout shows) for now playing.
use super::{Battery, Disk, Fut, Memory, NetBytes, Source, Ticks, Track, capture, parse_track};
use std::sync::Mutex;

#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}
impl FileTime {
    /// Milliseconds as a wrapping 32-bit tick, like the macOS counters.
    fn ms(&self) -> u64 {
        ((u64::from(self.high) << 32) | u64::from(self.low)) / 10_000
    }
}
#[repr(C)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total: u64,
    available: u64,
    page_total: u64,
    page_available: u64,
    virtual_total: u64,
    virtual_available: u64,
    extended: u64,
}
#[repr(C)]
#[derive(Default)]
struct PowerStatus {
    ac: u8,
    flag: u8,
    percent: u8,
    saver: u8,
    life: u32,
    full_life: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    fn GetDiskFreeSpaceExW(
        dir: *const u16,
        available: *mut u64,
        total: *mut u64,
        free: *mut u64,
    ) -> i32;
    fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
}
#[link(name = "iphlpapi")]
unsafe extern "system" {
    fn GetIfTable(table: *mut u8, size: *mut u32, order: i32) -> u32;
}

fn cpu() -> Option<Ticks> {
    let (mut idle, mut kernel, mut user) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    (unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0).then(|| {
        // Kernel time includes idle time: system = kernel - idle. Order: user, system, idle, nice.
        [
            user.ms() as u32,
            kernel.ms().saturating_sub(idle.ms()) as u32,
            idle.ms() as u32,
            0,
        ]
    })
}
fn memory() -> Option<Memory> {
    let mut status = MemoryStatus {
        length: size_of::<MemoryStatus>() as u32,
        load: 0,
        total: 0,
        available: 0,
        page_total: 0,
        page_available: 0,
        virtual_total: 0,
        virtual_available: 0,
        extended: 0,
    };
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.total > 0)
        .then(|| (status.total.saturating_sub(status.available), status.total))
}
fn disk() -> Option<Disk> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let path: Vec<u16> = format!("{drive}\\").encode_utf16().chain([0]).collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    (unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, &mut total, &mut free) } != 0
        && total > 0)
        .then_some((total, available.min(total)))
}
fn battery() -> Option<Battery> {
    let mut status = PowerStatus::default();
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    // Flag 128: no battery. Percent 255: unknown.
    let charge =
        (status.flag & 128 == 0 && status.percent <= 100).then(|| f64::from(status.percent));
    Some((charge, status.ac != 0))
}

/// What `GetIfTable` counted at the last read, and the total so far. The counters are 32-bit.
/// shortcut: a counter that wraps at 4 GB reads as no traffic for one sample; upgrade to GetIfTable2 if that matters.
static NET: Mutex<(u64, u64, u64, u64)> = Mutex::new((0, 0, 0, 0));
fn net() -> Option<NetBytes> {
    let mut size = 0u32;
    unsafe { GetIfTable(std::ptr::null_mut(), &mut size, 0) };
    let mut buffer = vec![0u8; size.max(4) as usize];
    if unsafe { GetIfTable(buffer.as_mut_ptr(), &mut size, 0) } != 0 {
        return None;
    }
    // MIB_IFTABLE: a count, then MIB_IFROW entries of 860 bytes (type at 516, octets in at 552, out at 576).
    const ROW: usize = 860;
    let word = |at: usize| {
        buffer
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let rows = word(0)? as usize;
    let (mut received, mut sent) = (0u64, 0u64);
    for i in 0..rows {
        let base = 4 + i * ROW;
        if word(base + 516)? == 24 {
            continue; // software loopback
        }
        received += u64::from(word(base + 552)?);
        sent += u64::from(word(base + 576)?);
    }
    let mut last = NET.lock().unwrap_or_else(|e| e.into_inner());
    last.2 += received.saturating_sub(last.0);
    last.3 += sent.saturating_sub(last.1);
    (last.0, last.1) = (received, sent);
    Some((last.2, last.3))
}

/// The current media session as the JSON `parse_track` reads; `{}` when nothing is open. Windows PowerShell 5.1.
const PLAYER_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType = WindowsRuntime]
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Wait($operation, $type) { $task = $asTask.MakeGenericMethod($type).Invoke($null, @($operation)); $task.Wait(-1) | Out-Null; $task.Result }
$manager = Wait ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager]::RequestAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager])
$session = $manager.GetCurrentSession()
if (-not $session) { '{}'; exit }
$props = Wait ($session.TryGetMediaPropertiesAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties])
$timeline = $session.GetTimelineProperties()
@{
  player = ($session.SourceAppUserModelId -replace '\.exe$', '')
  title = $props.Title; artist = $props.Artist; album = $props.AlbumTitle
  position = $timeline.Position.TotalSeconds
  duration = ($timeline.EndTime - $timeline.StartTime).TotalSeconds
  playing = ([int]$session.GetPlaybackInfo().PlaybackStatus -eq 4)
} | ConvertTo-Json -Compress
"#;

pub struct WinSource;
impl WinSource {
    pub fn new() -> Self {
        WinSource
    }
}
impl Source for WinSource {
    fn cpu_ticks(&self) -> Option<Ticks> {
        cpu()
    }
    fn memory(&self) -> Fut<Option<Memory>> {
        Box::pin(async { memory() })
    }
    fn disk(&self) -> Fut<Option<Disk>> {
        Box::pin(async { disk() })
    }
    fn battery(&self) -> Fut<Option<Battery>> {
        Box::pin(async { battery() })
    }
    fn net_bytes(&self) -> Fut<Option<NetBytes>> {
        Box::pin(async { net() })
    }
    fn now_playing(&self) -> Fut<Option<Track>> {
        Box::pin(async { parse_track(&run_player_script().await?) })
    }
    // shortcut: no artwork; the media session's thumbnail is a stream that needs more WinRT than a script gives.
    fn artwork(&self, _: &Track) -> Fut<Option<String>> {
        Box::pin(async { None })
    }
}

pub async fn run_player_script() -> Option<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    capture(
        &format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"),
        &["-NoProfile", "-NonInteractive", "-Command", PLAYER_SCRIPT],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counters_read_real_numbers() {
        let (a, b) = (cpu().unwrap(), cpu().unwrap());
        assert!(a[2] > 0, "idle time should be above zero: {a:?}");
        assert!(
            b[0].wrapping_add(b[1]).wrapping_add(b[2])
                >= a[0].wrapping_add(a[1]).wrapping_add(a[2])
        );
        let (used, total) = memory().unwrap();
        assert!(
            total > (1 << 28) && used > 0 && used <= total,
            "{used} of {total}"
        );
        let (size, free) = disk().unwrap();
        assert!(size > (1 << 30) && free <= size, "{free} of {size}");
        let (charge, _on_mains) = battery().unwrap();
        assert!(charge.is_none_or(|c| (0.0..=100.0).contains(&c)));
        let (first, second) = (net().unwrap(), net().unwrap());
        assert!(second.0 >= first.0 && second.1 >= first.1);
    }

    /// The media-session script must load its Windows Runtime types and run. With nothing playing it prints `{}`.
    #[tokio::test]
    async fn the_now_playing_script_runs() {
        let output = run_player_script().await.expect("the script failed to run");
        assert!(
            serde_json::from_str::<serde_json::Value>(output.trim()).is_ok(),
            "{output}"
        );
    }
}
