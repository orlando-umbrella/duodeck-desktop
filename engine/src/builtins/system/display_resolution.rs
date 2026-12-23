//! Switches the main display's resolution and optional refresh rate.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "display-resolution",
    name: "Display resolution",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: Option<u32>,
}

impl Target {
    pub fn parse(settings: &Value) -> Result<Self> {
        let width = settings["width"]
            .as_u64()
            .filter(|&v| (640..=15360).contains(&v))
            .context("width must be between 640 and 15360")? as u32;
        let height = settings["height"]
            .as_u64()
            .filter(|&v| (480..=8640).contains(&v))
            .context("height must be between 480 and 8640")? as u32;
        let refresh_hz = match settings.get("refreshRate") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let hz = v
                    .as_u64()
                    .filter(|&n| n <= 480)
                    .context("refreshRate must be 0..=480")? as u32;
                (hz > 0).then_some(hz)
            }
        };
        Ok(Self {
            width,
            height,
            refresh_hz,
        })
    }
}

fn form() -> Value {
    json!({
        "Settings": [
            {"key": "width", "type": "number", "label": "Width (px)", "default": 1920, "min": 640, "max": 15360, "step": 1, "required": true},
            {"key": "height", "type": "number", "label": "Height (px)", "default": 1080, "min": 480, "max": 8640, "step": 1, "required": true},
            {"key": "refreshRate", "type": "number", "label": "Refresh rate (Hz, 0 = any)", "default": 0, "min": 0, "max": 480, "step": 1}
        ],
        "Icon": "monitor"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let target = Target::parse(settings)?;
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(move || mac_set_resolution(target)).await?
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || win_set_resolution(target)).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = target;
        bail!("display resolution requires macOS or Windows")
    }
}

#[cfg(target_os = "macos")]
fn mac_set_resolution(target: Target) -> Result<()> {
    use std::{ffi::c_void, ptr::null};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyAllDisplayModes(display: u32, options: *const c_void) -> *const c_void;
        fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeGetHeight(mode: *const c_void) -> usize;
        fn CGDisplayModeGetRefreshRate(mode: *const c_void) -> f64;
        fn CGDisplaySetDisplayMode(
            display: u32,
            mode: *const c_void,
            options: *const c_void,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFRelease(value: *const c_void);
    }

    unsafe {
        let display = CGMainDisplayID();
        let modes = CGDisplayCopyAllDisplayModes(display, null());
        if modes.is_null() {
            bail!("could not list display modes");
        }
        let count = CFArrayGetCount(modes);
        let mut chosen: *const c_void = null();
        let mut best_hz = -1.0f64;
        for i in 0..count {
            let mode = CFArrayGetValueAtIndex(modes, i);
            let w = CGDisplayModeGetWidth(mode) as u32;
            let h = CGDisplayModeGetHeight(mode) as u32;
            if w != target.width || h != target.height {
                continue;
            }
            let hz = CGDisplayModeGetRefreshRate(mode);
            if let Some(want) = target.refresh_hz {
                if hz > 0.0 && (hz.round() as u32) != want {
                    continue;
                }
                chosen = mode;
                break;
            } else if hz >= best_hz {
                best_hz = hz;
                chosen = mode;
            }
        }
        let result = if chosen.is_null() {
            Err(anyhow::anyhow!(
                "no display mode matches {}x{}",
                target.width,
                target.height
            ))
        } else if CGDisplaySetDisplayMode(display, chosen, null()) != 0 {
            Err(anyhow::anyhow!("macOS refused the display mode"))
        } else {
            Ok(())
        };
        CFRelease(modes);
        result
    }
}

#[cfg(windows)]
fn win_set_resolution(target: Target) -> Result<()> {
    use std::ptr::null;

    const DM_PELSWIDTH: u32 = 0x0008_0000;
    const DM_PELSHEIGHT: u32 = 0x0010_0000;
    const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;
    const CDS_UPDATEREGISTRY: u32 = 0x0000_0001;
    const DISP_CHANGE_SUCCESSFUL: i32 = 0;

    // Minimal layout-accurate DEVMODEW (220 bytes on x86_64 Windows).
    #[allow(dead_code)]
    #[repr(C)]
    struct DevModeW {
        device_name: [u16; 32],
        spec_version: u16,
        driver_version: u16,
        size: u16,
        driver_extra: u16,
        fields: u32,
        position_x: i32,
        position_y: i32,
        display_orientation: u32,
        display_fixed_output: u32,
        color: i16,
        duplex: i16,
        y_resolution: i16,
        tt_option: i16,
        collate: i16,
        form_name: [u16; 32],
        log_pixels: u16,
        bits_per_pel: u32,
        pels_width: u32,
        pels_height: u32,
        display_flags: u32,
        display_frequency: u32,
        icm_method: u32,
        icm_intent: u32,
        media_type: u32,
        dither_type: u32,
        reserved1: u32,
        reserved2: u32,
        panning_width: u32,
        panning_height: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ChangeDisplaySettingsExW(
            device_name: *const u16,
            dev_mode: *const DevModeW,
            hwnd: *const std::ffi::c_void,
            flags: u32,
            lparam: *const std::ffi::c_void,
        ) -> i32;
    }

    let mut mode = DevModeW {
        device_name: [0; 32],
        spec_version: 0,
        driver_version: 0,
        size: size_of::<DevModeW>() as u16,
        driver_extra: 0,
        fields: DM_PELSWIDTH | DM_PELSHEIGHT,
        position_x: 0,
        position_y: 0,
        display_orientation: 0,
        display_fixed_output: 0,
        color: 0,
        duplex: 0,
        y_resolution: 0,
        tt_option: 0,
        collate: 0,
        form_name: [0; 32],
        log_pixels: 0,
        bits_per_pel: 0,
        pels_width: target.width,
        pels_height: target.height,
        display_flags: 0,
        display_frequency: target.refresh_hz.unwrap_or(0),
        icm_method: 0,
        icm_intent: 0,
        media_type: 0,
        dither_type: 0,
        reserved1: 0,
        reserved2: 0,
        panning_width: 0,
        panning_height: 0,
    };
    if target.refresh_hz.is_some() {
        mode.fields |= DM_DISPLAYFREQUENCY;
    }
    let status =
        unsafe { ChangeDisplaySettingsExW(null(), &mode, null(), CDS_UPDATEREGISTRY, null()) };
    if status != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsExW failed with code {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resolution_and_refresh_rate() {
        let t = Target::parse(&json!({"width": 1920, "height": 1080})).unwrap();
        assert_eq!(
            t,
            Target {
                width: 1920,
                height: 1080,
                refresh_hz: None
            }
        );
        let t = Target::parse(&json!({"width": 2560, "height": 1440, "refreshRate": 120})).unwrap();
        assert_eq!(t.refresh_hz, Some(120));
        assert!(Target::parse(&json!({"width": 100, "height": 1080})).is_err());
        assert!(Target::parse(&json!({"width": 1920, "height": 100})).is_err());
    }
}
