//! Shuts down or restarts the computer. Always marked sensitive so phones confirm with Face ID / passcode.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "power",
    name: "Shut down or restart",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Restart,
    Shutdown,
}

impl Mode {
    pub fn parse(settings: &Value) -> Result<Self> {
        match settings.get("mode") {
            None | Some(Value::Null) => Ok(Self::Restart),
            Some(Value::String(s)) => match s.as_str() {
                "restart" => Ok(Self::Restart),
                "shutdown" => Ok(Self::Shutdown),
                other => bail!("power mode must be restart or shutdown, not {other:?}"),
            },
            Some(_) => bail!("power mode must be restart or shutdown"),
        }
    }
}

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Action",
            "default": "restart",
            "options": [
                {"value": "restart", "label": "Restart"},
                {"value": "shutdown", "label": "Shut down"}
            ]
        }],
        "Icon": "power"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let mode = Mode::parse(settings)?;
    #[cfg(target_os = "macos")]
    {
        let script = match mode {
            Mode::Restart => "tell application \"System Events\" to restart",
            Mode::Shutdown => "tell application \"System Events\" to shut down",
        };
        crate::computer::run("/usr/bin/osascript", &["-e", script]).await
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || win_power(mode)).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = mode;
        bail!("power control requires macOS or Windows")
    }
}

#[cfg(windows)]
fn win_power(mode: Mode) -> Result<()> {
    use std::{ffi::c_void, ptr::null_mut};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Luid {
        low: u32,
        high: i32,
    }
    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct LuidAndAttributes {
        luid: Luid,
        attributes: u32,
    }
    #[allow(dead_code)]
    #[repr(C)]
    struct TokenPrivileges {
        count: u32,
        privileges: [LuidAndAttributes; 1],
    }

    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_QUERY: u32 = 0x0008;
    const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;
    const EWX_REBOOT: u32 = 0x0000_0002;
    const EWX_POWEROFF: u32 = 0x0000_0008;
    const SHTDN_REASON_MAJOR_OTHER: u32 = 0x0000_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
        fn AdjustTokenPrivileges(
            token: *mut c_void,
            disable_all: i32,
            new_state: *const TokenPrivileges,
            buffer_len: u32,
            previous: *mut c_void,
            return_len: *mut u32,
        ) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ExitWindowsEx(flags: u32, reason: u32) -> i32;
    }

    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            bail!("could not open process token for shutdown privilege");
        }
        let name: Vec<u16> = "SeShutdownPrivilege".encode_utf16().chain([0]).collect();
        let mut luid = Luid::default();
        let ok = LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) != 0;
        if ok {
            let privs = TokenPrivileges {
                count: 1,
                privileges: [LuidAndAttributes {
                    luid,
                    attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            AdjustTokenPrivileges(token, 0, &privs, 0, null_mut(), null_mut());
        }
        CloseHandle(token);
        if !ok {
            bail!("could not look up shutdown privilege");
        }
        let flags = match mode {
            Mode::Restart => EWX_REBOOT,
            Mode::Shutdown => EWX_POWEROFF,
        };
        if ExitWindowsEx(flags, SHTDN_REASON_MAJOR_OTHER) == 0 {
            bail!("Windows refused the power request");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_power_modes_and_is_always_sensitive() {
        assert_eq!(Mode::parse(&json!({})).unwrap(), Mode::Restart);
        assert_eq!(
            Mode::parse(&json!({"mode": "restart"})).unwrap(),
            Mode::Restart
        );
        assert_eq!(
            Mode::parse(&json!({"mode": "shutdown"})).unwrap(),
            Mode::Shutdown
        );
        for bad in [
            json!({"mode": "logout"}),
            json!({"mode": ""}),
            json!({"mode": 4}),
        ] {
            assert!(Mode::parse(&bad).is_err(), "{bad}");
        }
        const { assert!(ACTION.sensitive) };
    }
}
