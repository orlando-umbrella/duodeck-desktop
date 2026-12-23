//! External monitor brightness and input switching via Windows DXVA2 DDC/CI (`SetVCPFeature`).
//! Mac Apple Silicon DDC/CI requires private `IOAVService` and is skipped.
use crate::builtins::{Builtin, KEY};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "monitor-ddc",
    name: "External monitor (DDC/CI)",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

/// VCP codes defined by VESA MCCS.
#[cfg(windows)]
const VCP_BRIGHTNESS: u8 = 0x10;
#[cfg(windows)]
const VCP_INPUT_SELECT: u8 = 0x60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    BrightnessUp(u32),
    BrightnessDown(u32),
    BrightnessSet(u32),
    Input(u32),
}

impl Command {
    pub fn parse(settings: &Value) -> Result<Self> {
        let cmd = settings
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("brightness-up");
        let val = settings.get("value").and_then(Value::as_u64);
        match cmd {
            "brightness-up" => Ok(Self::BrightnessUp(val.unwrap_or(10).clamp(1, 100) as u32)),
            "brightness-down" => Ok(Self::BrightnessDown(val.unwrap_or(10).clamp(1, 100) as u32)),
            "brightness-set" => Ok(Self::BrightnessSet(val.unwrap_or(50).min(100) as u32)),
            "input" => {
                let code = val
                    .filter(|&v| v <= 255)
                    .ok_or_else(|| anyhow::anyhow!("input VCP value must be 0..=255"))?;
                Ok(Self::Input(code as u32))
            }
            other => bail!("unknown DDC/CI command {other:?}"),
        }
    }
}

fn form() -> Value {
    json!({
        "Settings": [
            {
                "key": "command",
                "type": "enum",
                "label": "Action",
                "default": "brightness-up",
                "options": [
                    {"value": "brightness-up", "label": "Brightness up"},
                    {"value": "brightness-down", "label": "Brightness down"},
                    {"value": "brightness-set", "label": "Set brightness"},
                    {"value": "input", "label": "Switch input (VCP 0x60)"}
                ]
            },
            {
                "key": "value",
                "type": "number",
                "label": "Amount / Level / Input code",
                "default": 10,
                "min": 0,
                "max": 255,
                "step": 1
            }
        ],
        "Icon": "monitor"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let command = Command::parse(settings)?;
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || win_ddc(command)).await?
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        bail!("DDC/CI external monitor control requires Windows")
    }
}

#[cfg(windows)]
fn win_ddc(command: Command) -> Result<()> {
    use std::{ffi::c_void, ptr::null_mut};

    #[allow(dead_code)]
    #[repr(C)]
    struct PhysicalMonitor {
        handle: *mut c_void,
        description: [u16; 128],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            clip: *const c_void,
            callback: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const c_void,
                isize,
            ) -> i32,
            data: isize,
        ) -> i32;
    }
    #[link(name = "dxva2")]
    unsafe extern "system" {
        fn GetNumberOfPhysicalMonitorsFromHMONITOR(monitor: *mut c_void, count: *mut u32) -> i32;
        fn GetPhysicalMonitorsFromHMONITOR(
            monitor: *mut c_void,
            size: u32,
            array: *mut PhysicalMonitor,
        ) -> i32;
        fn DestroyPhysicalMonitors(size: u32, array: *mut PhysicalMonitor) -> i32;
        fn GetVCPFeatureAndVCPFeatureReply(
            monitor: *mut c_void,
            vcp: u8,
            pvct: *mut u32,
            current: *mut u32,
            maximum: *mut u32,
        ) -> i32;
        fn SetVCPFeature(monitor: *mut c_void, vcp: u8, new_value: u32) -> i32;
    }

    unsafe extern "system" fn collect(
        hmonitor: *mut c_void,
        _hdc: *mut c_void,
        _rect: *const c_void,
        data: isize,
    ) -> i32 {
        let list = unsafe { &mut *(data as *mut Vec<*mut c_void>) };
        list.push(hmonitor);
        1
    }

    let mut monitors: Vec<*mut c_void> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null_mut(),
            collect,
            (&mut monitors as *mut Vec<*mut c_void>) as isize,
        );
    }
    let mut updated = 0usize;
    for hmon in monitors {
        let mut count = 0u32;
        if unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count) } == 0 || count == 0 {
            continue;
        }
        let mut phys: Vec<PhysicalMonitor> = (0..count)
            .map(|_| PhysicalMonitor {
                handle: null_mut(),
                description: [0; 128],
            })
            .collect();
        if unsafe { GetPhysicalMonitorsFromHMONITOR(hmon, count, phys.as_mut_ptr()) } == 0 {
            continue;
        }
        for p in &phys {
            let ok = match command {
                Command::BrightnessSet(v) => unsafe { SetVCPFeature(p.handle, VCP_BRIGHTNESS, v) },
                Command::Input(v) => unsafe { SetVCPFeature(p.handle, VCP_INPUT_SELECT, v) },
                Command::BrightnessUp(step) | Command::BrightnessDown(step) => {
                    let (mut cur, mut max) = (0u32, 100u32);
                    if unsafe {
                        GetVCPFeatureAndVCPFeatureReply(
                            p.handle,
                            VCP_BRIGHTNESS,
                            null_mut(),
                            &mut cur,
                            &mut max,
                        )
                    } != 0
                    {
                        let cap = if max == 0 { 100 } else { max };
                        let next = match command {
                            Command::BrightnessUp(_) => cur.saturating_add(step).min(cap),
                            Command::BrightnessDown(_) => cur.saturating_sub(step),
                            _ => cur,
                        };
                        unsafe { SetVCPFeature(p.handle, VCP_BRIGHTNESS, next) }
                    } else {
                        0
                    }
                }
            };
            if ok != 0 {
                updated += 1;
            }
        }
        unsafe { DestroyPhysicalMonitors(count, phys.as_mut_ptr()) };
    }
    if updated == 0 {
        bail!("no DDC/CI-capable external monitor answered");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddc_commands() {
        assert_eq!(
            Command::parse(&json!({})).unwrap(),
            Command::BrightnessUp(10)
        );
        assert_eq!(
            Command::parse(&json!({"command": "brightness-down", "value": 15})).unwrap(),
            Command::BrightnessDown(15)
        );
        assert_eq!(
            Command::parse(&json!({"command": "brightness-set", "value": 80})).unwrap(),
            Command::BrightnessSet(80)
        );
        assert_eq!(
            Command::parse(&json!({"command": "input", "value": 17})).unwrap(),
            Command::Input(17)
        );
        assert!(Command::parse(&json!({"command": "input", "value": 999})).is_err());
        assert!(Command::parse(&json!({"command": "bogus"})).is_err());
    }
}
