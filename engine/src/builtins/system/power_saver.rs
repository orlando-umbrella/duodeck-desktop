//! Toggles Windows Power Saver / Balanced power plan via `powrprof`.
//! Mac Low Power Mode requires root (`pmset -a lowpowermode`) and is skipped.
use crate::builtins::{Builtin, KEY};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "power-saver",
    name: "Power saver",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Toggle,
    On,
    Off,
}

impl Mode {
    pub fn parse(settings: &Value) -> Result<Self> {
        match settings.get("mode") {
            None | Some(Value::Null) => Ok(Self::Toggle),
            Some(Value::String(s)) => match s.as_str() {
                "toggle" => Ok(Self::Toggle),
                "on" => Ok(Self::On),
                "off" => Ok(Self::Off),
                other => bail!("power saver mode must be toggle, on or off, not {other:?}"),
            },
            Some(_) => bail!("power saver mode must be toggle, on or off"),
        }
    }
}

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Mode",
            "default": "toggle",
            "options": [
                {"value": "toggle", "label": "Toggle"},
                {"value": "on", "label": "Power saver"},
                {"value": "off", "label": "Balanced"}
            ]
        }],
        "Icon": "leaf"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let mode = Mode::parse(settings)?;
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || win_power_saver(mode)).await?
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        bail!("power saver requires Windows")
    }
}

#[cfg(windows)]
fn win_power_saver(mode: Mode) -> Result<()> {
    use std::{ffi::c_void, ptr::null_mut};

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid(u32, u16, u16, [u8; 8]);

    // Standard Windows built-in power schemes: Power Saver and Balanced.
    const POWER_SAVER: Guid = Guid(
        0xA184_1308,
        0x3541,
        0x4FAB,
        [0xBC, 0x81, 0xF7, 0x15, 0x56, 0xF2, 0x0B, 0x4A],
    );
    const BALANCED: Guid = Guid(
        0x381B_4222,
        0xF694,
        0x41F0,
        [0x96, 0x85, 0xFF, 0x5B, 0xB2, 0x60, 0xDF, 0x2E],
    );

    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn PowerGetActiveScheme(user_key: *mut c_void, active: *mut *mut Guid) -> u32;
        fn PowerSetActiveScheme(user_key: *mut c_void, scheme: *const Guid) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(ptr: *mut c_void) -> *mut c_void;
    }

    let target = match mode {
        Mode::On => POWER_SAVER,
        Mode::Off => BALANCED,
        Mode::Toggle => {
            let mut active: *mut Guid = null_mut();
            let err = unsafe { PowerGetActiveScheme(null_mut(), &mut active) };
            if err != 0 || active.is_null() {
                bail!("could not read active Windows power scheme (error {err})");
            }
            let current = unsafe { *active };
            unsafe { LocalFree(active.cast()) };
            if current == POWER_SAVER {
                BALANCED
            } else {
                POWER_SAVER
            }
        }
    };
    let err = unsafe { PowerSetActiveScheme(null_mut(), &target) };
    if err != 0 {
        bail!("could not switch Windows power scheme (error {err})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_power_saver_modes() {
        assert_eq!(Mode::parse(&json!({})).unwrap(), Mode::Toggle);
        assert_eq!(Mode::parse(&json!({"mode": "on"})).unwrap(), Mode::On);
        assert_eq!(Mode::parse(&json!({"mode": "off"})).unwrap(), Mode::Off);
        assert!(Mode::parse(&json!({"mode": "turbo"})).is_err());
    }
}
