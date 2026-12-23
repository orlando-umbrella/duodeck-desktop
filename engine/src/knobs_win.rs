//! Volume (Core Audio endpoint, through its COM vtable) and brightness (WMI, through PowerShell) on Windows.
//! Same function names as the macOS module, so `knobs.rs` uses it as `mac`.
use super::{Reading, VolumeState};
use anyhow::{Context, Result, bail};
use std::{
    ffi::c_void, os::windows::process::CommandExt, process::Command, ptr::null_mut, sync::Mutex,
};

/// Read-modify-write of the level must not interleave when detents arrive faster than the system answers.
static LEVEL: Mutex<()> = Mutex::new(());

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);
const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid(
    0xBCDE0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid(
    0xA95664D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IAUDIO_ENDPOINT_VOLUME: Guid = Guid(
    0x5CDF2C82,
    0x841E,
    0x4546,
    [0x97, 0x22, 0x0C, 0xF7, 0x40, 0x78, 0x22, 0x9A],
);
const IID_IAUDIO_METER_INFORMATION: Guid = Guid(
    0xC02216F6,
    0x8C67,
    0x4B5B,
    [0x9D, 0x00, 0xD0, 0x08, 0xE7, 0x3E, 0x00, 0x64],
);
const CLSCTX_ALL: u32 = 0x17;

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: *mut c_void,
        context: u32,
        interface: *const Guid,
        out: *mut *mut c_void,
    ) -> i32;
}

/// The nth method of a COM object (IUnknown takes 0 to 2).
unsafe fn method<T: Copy>(object: *mut c_void, index: usize) -> T {
    unsafe {
        let table = *(object as *const *const usize);
        std::mem::transmute_copy(&*table.add(index))
    }
}
unsafe fn release(object: *mut c_void) {
    unsafe { method::<unsafe extern "system" fn(*mut c_void) -> u32>(object, 2)(object) };
}
fn check(what: &str, hr: i32) -> Result<()> {
    if hr < 0 {
        bail!("{what} failed: {:#010x}", hr as u32);
    }
    Ok(())
}

/// COM on this thread for as long as it lives.
struct Com(bool);
impl Com {
    fn new() -> Self {
        // 0 = multithreaded. An error because the thread already chose another mode still leaves COM usable.
        Com(unsafe { CoInitializeEx(null_mut(), 0) } >= 0)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// The default output device's IAudioEndpointVolume.
struct Endpoint(*mut c_void);
impl Endpoint {
    fn open() -> Result<Self> {
        Self::open_flow(0)
    }
    /// `flow` is 0 for the default speakers, 1 for the default microphone.
    fn open_flow(flow: u32) -> Result<Self> {
        Self::open_with(flow, &IID_IAUDIO_ENDPOINT_VOLUME)
    }
    /// `iid` is the interface to ask the device for: its volume control or its peak meter.
    fn open_with(flow: u32, iid: &Guid) -> Result<Self> {
        unsafe {
            let mut enumerator = null_mut();
            check(
                "audio enumerator",
                CoCreateInstance(
                    &CLSID_MM_DEVICE_ENUMERATOR,
                    null_mut(),
                    CLSCTX_ALL,
                    &IID_IMM_DEVICE_ENUMERATOR,
                    &mut enumerator,
                ),
            )?;
            // IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender, eMultimedia)
            let get_default: unsafe extern "system" fn(
                *mut c_void,
                u32,
                u32,
                *mut *mut c_void,
            ) -> i32 = method(enumerator, 4);
            let mut device = null_mut();
            let hr = get_default(enumerator, flow, 1, &mut device);
            release(enumerator);
            check("no output device", hr)?;
            // IMMDevice::Activate
            let activate: unsafe extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *mut c_void,
                *mut *mut c_void,
            ) -> i32 = method(device, 3);
            let mut volume = null_mut();
            let hr = activate(device, iid, CLSCTX_ALL, null_mut(), &mut volume);
            release(device);
            check("volume control", hr)?;
            Ok(Endpoint(volume))
        }
    }
    fn level(&self) -> Result<f64> {
        let mut level = 0f32;
        let get: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
            unsafe { method(self.0, 9) };
        check("read volume", unsafe { get(self.0, &mut level) })?;
        Ok(f64::from(level).clamp(0.0, 1.0))
    }
    fn set_level(&self, level: f64) -> Result<()> {
        let set: unsafe extern "system" fn(*mut c_void, f32, *const Guid) -> i32 =
            unsafe { method(self.0, 7) };
        check("set volume", unsafe {
            set(self.0, level.clamp(0.0, 1.0) as f32, std::ptr::null())
        })
    }
    fn muted(&self) -> bool {
        let mut muted = 0i32;
        let get: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
            unsafe { method(self.0, 15) };
        (unsafe { get(self.0, &mut muted) }) >= 0 && muted != 0
    }
    fn set_muted(&self, muted: bool) -> Result<()> {
        let set: unsafe extern "system" fn(*mut c_void, i32, *const Guid) -> i32 =
            unsafe { method(self.0, 14) };
        check("set mute", unsafe {
            set(self.0, i32::from(muted), std::ptr::null())
        })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        unsafe { release(self.0) };
    }
}

pub fn volume() -> Result<VolumeState> {
    let _com = Com::new();
    let endpoint = Endpoint::open()?;
    // A device without a volume control (HDMI, some DACs) cannot be turned: say so.
    Ok(match endpoint.level() {
        Ok(level) => VolumeState {
            level: Some(level),
            muted: endpoint.muted(),
        },
        Err(_) => VolumeState {
            level: None,
            muted: false,
        },
    })
}
pub fn step_volume(delta: f64) -> Result<()> {
    let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
    let _com = Com::new();
    let endpoint = Endpoint::open()?;
    let level = endpoint.level()?;
    // As with the keyboard keys, turning the volume up from muted unmutes it.
    if endpoint.muted() {
        endpoint.set_muted(false)?;
        if delta > 0.0 {
            return Ok(());
        }
    }
    endpoint.set_level(level + delta)
}
pub fn set_volume(level: f64) -> Result<()> {
    let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
    let _com = Com::new();
    let endpoint = Endpoint::open()?;
    endpoint.set_level(level)?;
    // After the level, so the old one is never heard.
    if endpoint.muted() {
        endpoint.set_muted(false)?;
    }
    Ok(())
}
pub fn toggle_mute() -> Result<()> {
    let _com = Com::new();
    let endpoint = Endpoint::open()?;
    endpoint.set_muted(!endpoint.muted())
}

/// The loudest the default speakers have been since the last call, 0..1 (what is playing, whatever the volume).
pub fn output_peak() -> Result<f64> {
    let _com = Com::new();
    let meter = Endpoint::open_with(0, &IID_IAUDIO_METER_INFORMATION)?;
    let mut peak = 0f32;
    // IAudioMeterInformation::GetPeakValue
    let get: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
        unsafe { method(meter.0, 3) };
    check("read the level", unsafe { get(meter.0, &mut peak) })?;
    Ok(f64::from(peak).clamp(0.0, 1.0))
}
pub fn toggle_mic_mute() -> Result<()> {
    let _com = Com::new();
    let endpoint = Endpoint::open_flow(1)?;
    endpoint.set_muted(!endpoint.muted())
}

// ---- brightness: the laptop panel's WMI brightness (desktop monitors have none) ----

/// Runs a fixed Windows PowerShell script (numbers only are ever formatted into it) and returns what it printed.
fn powershell(script: &str) -> Result<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let output = Command::new(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ))
    .args(["-NoProfile", "-NonInteractive", "-Command", script])
    .creation_flags(0x0800_0000) // no console window
    .stdin(std::process::Stdio::null())
    .output()
    .context("cannot run PowerShell")?;
    if !output.status.success() {
        bail!("the display did not answer");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
const BRIGHTNESS: &str = "(Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightness -ErrorAction Stop | Select-Object -First 1).CurrentBrightness";
fn read_brightness() -> Result<f64> {
    let percent: f64 = powershell(BRIGHTNESS)?
        .parse()
        .context("no brightness reading")?;
    Ok((percent / 100.0).clamp(0.0, 1.0))
}
fn write_brightness(level: f64) -> Result<()> {
    let percent = (level.clamp(0.0, 1.0) * 100.0).round() as u32;
    powershell(&format!(
        "Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightnessMethods -ErrorAction Stop | Select-Object -First 1 | Invoke-CimMethod -MethodName WmiSetBrightness -Arguments @{{Timeout=0;Brightness={percent}}} | Out-Null"
    ))
    .map(drop)
}
pub fn builtin_display() -> Option<u32> {
    read_brightness().ok().map(|_| 0)
}
pub fn brightness() -> Result<Reading> {
    let Ok(level) = read_brightness() else {
        return Ok(Reading::none("No built-in display"));
    };
    Ok(Reading {
        value: super::percent(level),
        level: Some(level),
    })
}
pub fn step_brightness(delta: f64) -> Result<()> {
    let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
    write_brightness(read_brightness()? + delta)
}
pub fn set_brightness(level: f64) -> Result<()> {
    let _guard = LEVEL.lock().unwrap_or_else(|e| e.into_inner());
    write_brightness(level)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hosted runner has no sound card: the call chain (COM, the enumerator, the device lookup) must run and
    /// fail cleanly, not crash or hang. On a PC with a device it reads a real level.
    #[test]
    fn the_audio_chain_runs_and_fails_cleanly_without_a_device() {
        match volume() {
            Ok(state) => assert!(state.level.is_none_or(|l| (0.0..=1.0).contains(&l))),
            Err(e) => println!("no audio device here: {e}"),
        }
    }

    #[test]
    fn a_pc_without_a_laptop_panel_says_so() {
        // Reads through PowerShell and WMI; a desktop or a runner answers "no built-in display".
        let reading = brightness().unwrap();
        assert!(reading.level.is_some() || reading.value == "No built-in display");
    }
}
