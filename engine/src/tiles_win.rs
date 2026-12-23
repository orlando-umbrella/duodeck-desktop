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
    fn appearance(&self) -> Fut<bool> {
        Box::pin(async { crate::computer::win_is_dark() })
    }
    fn gpu(&self) -> Fut<Option<f64>> {
        Box::pin(async { tokio::task::spawn_blocking(win_gpu).await.ok().flatten() })
    }
    fn bt_battery(&self) -> Fut<Option<(String, u8)>> {
        Box::pin(async {
            tokio::task::spawn_blocking(win_bt_battery)
                .await
                .ok()
                .flatten()
        })
    }
    fn wifi(&self) -> Fut<Option<(String, Option<u8>)>> {
        Box::pin(async { tokio::task::spawn_blocking(win_wifi).await.ok().flatten() })
    }
    fn thermal(&self) -> Fut<Option<(String, bool)>> {
        Box::pin(async {
            let mut status = PowerStatus::default();
            if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
                return None;
            }
            let saver = status.saver != 0;
            // Windows does not expose a generic user-mode CPU thermal sensor without admin/WMI.
            Some((if saver { "Battery Saver" } else { "Normal" }.into(), saver))
        })
    }
}

/// GPU utilization (%) across Windows GPU Engine PDH counters.
fn win_gpu() -> Option<f64> {
    use std::{ffi::c_void, ptr::null_mut};

    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PdhFmtCounterValue {
        status: u32,
        value: f64,
    }
    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PdhFmtCounterValueItemW {
        name: *mut u16,
        fmt: PdhFmtCounterValue,
    }

    #[link(name = "pdh")]
    unsafe extern "system" {
        fn PdhOpenQueryW(source: *const u16, user_data: usize, query: *mut *mut c_void) -> u32;
        fn PdhAddEnglishCounterW(
            query: *mut c_void,
            path: *const u16,
            user_data: usize,
            counter: *mut *mut c_void,
        ) -> u32;
        fn PdhCollectQueryData(query: *mut c_void) -> u32;
        fn PdhGetFormattedCounterArrayW(
            counter: *mut c_void,
            format: u32,
            buffer_size: *mut u32,
            item_count: *mut u32,
            item_buffer: *mut PdhFmtCounterValueItemW,
        ) -> u32;
        fn PdhCloseQuery(query: *mut c_void) -> u32;
    }

    let mut query = null_mut();
    if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
        return None;
    }
    let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage"
        .encode_utf16()
        .chain([0])
        .collect();
    let mut counter = null_mut();
    let added = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
    if added != 0 {
        unsafe { PdhCloseQuery(query) };
        return None;
    }
    let _ = unsafe { PdhCollectQueryData(query) };
    std::thread::sleep(std::time::Duration::from_millis(120));
    if unsafe { PdhCollectQueryData(query) } != 0 {
        unsafe { PdhCloseQuery(query) };
        return None;
    }
    let (mut buf_size, mut count) = (0u32, 0u32);
    let first = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut count,
            null_mut(),
        )
    };
    let result = if (first == PDH_MORE_DATA || first == 0) && buf_size > 0 {
        let mut raw = vec![0u8; buf_size as usize];
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut count,
                raw.as_mut_ptr().cast::<PdhFmtCounterValueItemW>(),
            )
        };
        if status == 0 && count > 0 {
            let items = unsafe {
                std::slice::from_raw_parts(
                    raw.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                    count as usize,
                )
            };
            let total: f64 = items
                .iter()
                .filter(|item| item.fmt.status == 0 && item.fmt.value.is_finite())
                .map(|item| item.fmt.value)
                .sum();
            Some(total.clamp(0.0, 100.0))
        } else {
            None
        }
    } else {
        None
    };
    unsafe { PdhCloseQuery(query) };
    result
}

/// First connected Bluetooth device reporting `DEVPKEY_Bluetooth_Battery`.
fn win_bt_battery() -> Option<(String, u8)> {
    use std::{ffi::c_void, ptr::null_mut};

    const DIGCF_PRESENT: u32 = 0x0000_0002;
    const DIGCF_ALLCLASSES: u32 = 0x0000_0004;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DevPropKey {
        fmtid: Guid,
        pid: u32,
    }
    #[allow(dead_code)]
    #[repr(C)]
    struct SpDevInfoData {
        cb_size: u32,
        class_guid: Guid,
        dev_inst: u32,
        reserved: usize,
    }

    const DEVPKEY_BLUETOOTH_BATTERY: DevPropKey = DevPropKey {
        fmtid: Guid(
            0x104E_A319,
            0x6EE2,
            0x4701,
            [0xBD, 0x47, 0x8D, 0xDB, 0xF4, 0x25, 0xBB, 0xE5],
        ),
        pid: 2,
    };
    const DEVPKEY_NAME: DevPropKey = DevPropKey {
        fmtid: Guid(
            0xB725_F130,
            0x47EF,
            0x101A,
            [0xA5, 0xF1, 0x02, 0x60, 0x8C, 0x9E, 0xEB, 0xAC],
        ),
        pid: 10,
    };

    #[link(name = "setupapi")]
    unsafe extern "system" {
        fn SetupDiGetClassDevsW(
            class_guid: *const Guid,
            enumerator: *const u16,
            hwnd: *mut c_void,
            flags: u32,
        ) -> *mut c_void;
        fn SetupDiEnumDeviceInfo(set: *mut c_void, index: u32, data: *mut SpDevInfoData) -> i32;
        fn SetupDiGetDevicePropertyW(
            set: *mut c_void,
            data: *const SpDevInfoData,
            key: *const DevPropKey,
            prop_type: *mut u32,
            buf: *mut u8,
            buf_size: u32,
            required: *mut u32,
            flags: u32,
        ) -> i32;
        fn SetupDiDestroyDeviceInfoList(set: *mut c_void) -> i32;
    }

    let set = unsafe {
        SetupDiGetClassDevsW(
            std::ptr::null(),
            std::ptr::null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_ALLCLASSES,
        )
    };
    if set.is_null() || set == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut found = None;
    let mut index = 0u32;
    loop {
        let mut data = SpDevInfoData {
            cb_size: size_of::<SpDevInfoData>() as u32,
            class_guid: Guid(0, 0, 0, [0; 8]),
            dev_inst: 0,
            reserved: 0,
        };
        if unsafe { SetupDiEnumDeviceInfo(set, index, &mut data) } == 0 {
            break;
        }
        index += 1;
        let mut prop_type = 0u32;
        let mut level = 0u8;
        let mut req = 0u32;
        if unsafe {
            SetupDiGetDevicePropertyW(
                set,
                &data,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                &mut level,
                1,
                &mut req,
                0,
            )
        } != 0
        {
            let mut name_buf = [0u16; 128];
            let mut name_req = 0u32;
            let name = if unsafe {
                SetupDiGetDevicePropertyW(
                    set,
                    &data,
                    &DEVPKEY_NAME,
                    &mut prop_type,
                    name_buf.as_mut_ptr().cast::<u8>(),
                    (name_buf.len() * 2) as u32,
                    &mut name_req,
                    0,
                )
            } != 0
            {
                let len = name_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(name_buf.len());
                String::from_utf16_lossy(&name_buf[..len])
            } else {
                "Bluetooth".into()
            };
            found = Some((name, level));
            break;
        }
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    found
}

/// Active Wi-Fi SSID and signal quality (0..100%) via `wlanapi`.
fn win_wifi() -> Option<(String, Option<u8>)> {
    use std::{ffi::c_void, ptr::null_mut};

    const WLAN_INTF_OPCODE_CURRENT_CONNECTION: u32 = 7;

    #[allow(dead_code)]
    #[repr(C)]
    struct WlanInterfaceInfo {
        guid: [u8; 16],
        description: [u16; 256],
        state: u32,
    }
    #[allow(dead_code)]
    #[repr(C)]
    struct WlanInterfaceInfoList {
        count: u32,
        index: u32,
        items: [WlanInterfaceInfo; 1],
    }
    #[repr(C)]
    struct Dot11Ssid {
        length: u32,
        ssid: [u8; 32],
    }
    #[allow(dead_code)]
    #[repr(C)]
    struct WlanAssociationAttributes {
        ssid: Dot11Ssid,
        bss_type: u32,
        bssid: [u8; 6],
        phy_type: u32,
        phy_index: u32,
        signal_quality: u32,
    }
    #[allow(dead_code)]
    #[repr(C)]
    struct WlanConnectionAttributes {
        state: u32,
        mode: u32,
        profile_name: [u16; 256],
        assoc: WlanAssociationAttributes,
    }

    #[link(name = "wlanapi")]
    unsafe extern "system" {
        fn WlanOpenHandle(
            version: u32,
            reserved: *mut c_void,
            negotiated: *mut u32,
            handle: *mut *mut c_void,
        ) -> u32;
        fn WlanCloseHandle(handle: *mut c_void, reserved: *mut c_void) -> u32;
        fn WlanEnumInterfaces(
            handle: *mut c_void,
            reserved: *mut c_void,
            list: *mut *mut WlanInterfaceInfoList,
        ) -> u32;
        fn WlanQueryInterface(
            handle: *mut c_void,
            guid: *const u8,
            opcode: u32,
            reserved: *mut c_void,
            data_size: *mut u32,
            data: *mut *mut c_void,
            value_type: *mut u32,
        ) -> u32;
        fn WlanFreeMemory(memory: *mut c_void);
    }

    let (mut negotiated, mut handle) = (0u32, null_mut());
    if unsafe { WlanOpenHandle(2, null_mut(), &mut negotiated, &mut handle) } != 0
        || handle.is_null()
    {
        return None;
    }
    let mut list: *mut WlanInterfaceInfoList = null_mut();
    let mut found = None;
    if unsafe { WlanEnumInterfaces(handle, null_mut(), &mut list) } == 0 && !list.is_null() {
        let count = unsafe { (*list).count } as usize;
        let base = unsafe { (*list).items.as_ptr() };
        for i in 0..count {
            let iface = unsafe { &*base.add(i) };
            let (mut size, mut data, mut vtype) = (0u32, null_mut(), 0u32);
            if unsafe {
                WlanQueryInterface(
                    handle,
                    iface.guid.as_ptr(),
                    WLAN_INTF_OPCODE_CURRENT_CONNECTION,
                    null_mut(),
                    &mut size,
                    &mut data,
                    &mut vtype,
                )
            } == 0
                && !data.is_null()
                && (size as usize) >= size_of::<WlanConnectionAttributes>()
            {
                let conn = unsafe { &*data.cast::<WlanConnectionAttributes>() };
                let len = (conn.assoc.ssid.length as usize).min(32);
                let ssid = String::from_utf8_lossy(&conn.assoc.ssid.ssid[..len]).into_owned();
                let signal =
                    (conn.assoc.signal_quality <= 100).then_some(conn.assoc.signal_quality as u8);
                unsafe { WlanFreeMemory(data) };
                if !ssid.is_empty() {
                    found = Some((ssid, signal));
                    break;
                }
            }
        }
        unsafe { WlanFreeMemory(list.cast()) };
    }
    unsafe { WlanCloseHandle(handle, null_mut()) };
    found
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
