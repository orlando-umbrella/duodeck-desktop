//! Switches display topology (Mirror / Extend, plus PC-only / Second-screen-only on Windows).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "display-mode",
    name: "Display mode",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Extend,
    Mirror,
    Internal,
    External,
}

impl Mode {
    pub fn parse(settings: &Value) -> Result<Self> {
        match settings.get("mode") {
            None | Some(Value::Null) => Ok(Self::Extend),
            Some(Value::String(s)) => match s.as_str() {
                "extend" => Ok(Self::Extend),
                "mirror" => Ok(Self::Mirror),
                "internal" => Ok(Self::Internal),
                "external" => Ok(Self::External),
                other => bail!(
                    "display mode must be extend, mirror, internal or external, not {other:?}"
                ),
            },
            Some(_) => bail!("display mode must be a string"),
        }
    }
}

fn form() -> Value {
    let options = if cfg!(windows) {
        json!([
            {"value": "extend", "label": "Extend"},
            {"value": "mirror", "label": "Mirror"},
            {"value": "internal", "label": "PC screen only"},
            {"value": "external", "label": "Second screen only"}
        ])
    } else {
        json!([
            {"value": "extend", "label": "Extend"},
            {"value": "mirror", "label": "Mirror"}
        ])
    };
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Mode",
            "default": "extend",
            "options": options
        }],
        "Icon": "monitor"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let mode = Mode::parse(settings)?;
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(move || mac_display_mode(mode)).await?
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || win_display_mode(mode)).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = mode;
        bail!("display mode requires macOS or Windows")
    }
}

#[cfg(target_os = "macos")]
fn mac_display_mode(mode: Mode) -> Result<()> {
    use std::{ffi::c_void, ptr::null_mut};

    const K_CG_NULL_DIRECT_DISPLAY: u32 = 0;
    const K_CG_CONFIGURE_PERMANENTLY: u32 = 2;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetOnlineDisplayList(max: u32, list: *mut u32, count: *mut u32) -> i32;
        fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
        fn CGConfigureDisplayMirrorOfDisplay(config: *mut c_void, display: u32, master: u32)
        -> i32;
        fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    }

    if matches!(mode, Mode::Internal | Mode::External) {
        bail!("PC-only and second-screen-only modes are only supported on Windows");
    }
    unsafe {
        let main = CGMainDisplayID();
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        if CGGetOnlineDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count) != 0 {
            bail!("could not list displays");
        }
        let others: Vec<u32> = displays[..count as usize]
            .iter()
            .copied()
            .filter(|&d| d != main)
            .collect();
        if others.is_empty() {
            bail!("connect a second display to switch mirror/extend");
        }
        let mut config = null_mut();
        if CGBeginDisplayConfiguration(&mut config) != 0 || config.is_null() {
            bail!("could not begin display configuration");
        }
        let master = match mode {
            Mode::Mirror => main,
            Mode::Extend => K_CG_NULL_DIRECT_DISPLAY,
            Mode::Internal | Mode::External => unreachable!(),
        };
        for display in others {
            if CGConfigureDisplayMirrorOfDisplay(config, display, master) != 0 {
                CGCancelDisplayConfiguration(config);
                bail!("could not configure display mirroring");
            }
        }
        if CGCompleteDisplayConfiguration(config, K_CG_CONFIGURE_PERMANENTLY) != 0 {
            bail!("could not apply display configuration");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn win_display_mode(mode: Mode) -> Result<()> {
    use std::{ffi::c_void, ptr::null};

    const SDC_TOPOLOGY_INTERNAL: u32 = 0x0000_0001;
    const SDC_TOPOLOGY_CLONE: u32 = 0x0000_0002;
    const SDC_TOPOLOGY_EXTEND: u32 = 0x0000_0004;
    const SDC_TOPOLOGY_EXTERNAL: u32 = 0x0000_0008;
    const SDC_APPLY: u32 = 0x0000_0080;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetDisplayConfig(
            num_path_array_elements: u32,
            path_array: *const c_void,
            num_mode_info_array_elements: u32,
            mode_info_array: *const c_void,
            flags: u32,
        ) -> i32;
    }

    let topology = match mode {
        Mode::Extend => SDC_TOPOLOGY_EXTEND,
        Mode::Mirror => SDC_TOPOLOGY_CLONE,
        Mode::Internal => SDC_TOPOLOGY_INTERNAL,
        Mode::External => SDC_TOPOLOGY_EXTERNAL,
    };
    let status = unsafe { SetDisplayConfig(0, null(), 0, null(), SDC_APPLY | topology) };
    if status != 0 {
        bail!("SetDisplayConfig failed with error {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_display_modes() {
        assert_eq!(Mode::parse(&json!({})).unwrap(), Mode::Extend);
        assert_eq!(
            Mode::parse(&json!({"mode": "mirror"})).unwrap(),
            Mode::Mirror
        );
        assert_eq!(
            Mode::parse(&json!({"mode": "internal"})).unwrap(),
            Mode::Internal
        );
        assert_eq!(
            Mode::parse(&json!({"mode": "external"})).unwrap(),
            Mode::External
        );
        assert!(Mode::parse(&json!({"mode": "unknown"})).is_err());
    }
}
