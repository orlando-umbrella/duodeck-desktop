//! Switches the default sound output (speakers, headphones, AirPlay) or input (microphone) to the next device.
//! macOS only: Windows has no documented way to change the default device.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const OUTPUT: Builtin = Builtin {
    id: "next-output",
    name: "Next sound output",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(output_form),
    run: Some(next_output),
};
pub const INPUT: Builtin = Builtin {
    id: "next-input",
    name: "Next microphone",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(input_form),
    run: Some(next_input),
};

fn output_form() -> Value {
    json!({"Icon":"speaker-hifi"})
}
fn input_form() -> Value {
    json!({"Icon":"microphone"})
}
fn next_output(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(switch(false))
}
fn next_input(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(switch(true))
}

/// The device after `current` in the list, wrapping round; none when there is no other one to pick.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn next_after(devices: &[u32], current: u32) -> Option<u32> {
    let start = devices
        .iter()
        .position(|d| *d == current)
        .map_or(0, |i| i + 1);
    let next = *devices.get(start % devices.len().max(1))?;
    (next != current).then_some(next)
}

async fn switch(input: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(move || mac::switch(input)).await?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = input;
        anyhow::bail!("switching the sound device needs macOS")
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Context, Result, bail};
    use std::{ffi::c_void, ptr::null};

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    const fn fourcc(code: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*code)
    }
    const SYSTEM_OBJECT: u32 = 1;

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyDataSize(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: u32,
            data: *const c_void,
        ) -> i32;
    }
    fn address(selector: &[u8; 4], scope: &[u8; 4]) -> Address {
        Address {
            selector: fourcc(selector),
            scope: fourcc(scope),
            element: 0,
        }
    }
    fn check(status: i32) -> Result<()> {
        if status != 0 {
            bail!("Core Audio error {status}");
        }
        Ok(())
    }

    pub fn switch(input: bool) -> Result<()> {
        let (default, scope) = if input {
            (b"dIn ", b"inpt")
        } else {
            (b"dOut", b"outp")
        };
        let list = address(b"dev#", b"glob");
        let chosen = address(default, b"glob");
        unsafe {
            let mut size = 0u32;
            check(AudioObjectGetPropertyDataSize(
                SYSTEM_OBJECT,
                &list,
                0,
                null(),
                &mut size,
            ))?;
            let mut devices = vec![0u32; size as usize / 4];
            check(AudioObjectGetPropertyData(
                SYSTEM_OBJECT,
                &list,
                0,
                null(),
                &mut size,
                devices.as_mut_ptr().cast(),
            ))?;
            // Only devices that have streams in this direction.
            let streams = address(b"stm#", scope);
            devices.retain(|device| {
                let mut size = 0u32;
                AudioObjectGetPropertyDataSize(*device, &streams, 0, null(), &mut size) == 0
                    && size > 0
            });
            let mut current = 0u32;
            let mut size = 4u32;
            check(AudioObjectGetPropertyData(
                SYSTEM_OBJECT,
                &chosen,
                0,
                null(),
                &mut size,
                (&mut current as *mut u32).cast(),
            ))?;
            let next =
                super::next_after(&devices, current).context("there is no other device to use")?;
            check(AudioObjectSetPropertyData(
                SYSTEM_OBJECT,
                &chosen,
                0,
                null(),
                4,
                (&next as *const u32).cast(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next_after;

    #[test]
    fn the_next_device_wraps_and_one_device_has_no_next() {
        assert_eq!(next_after(&[5, 7, 9], 5), Some(7));
        assert_eq!(next_after(&[5, 7, 9], 9), Some(5));
        assert_eq!(next_after(&[5, 7, 9], 3), Some(5));
        assert_eq!(next_after(&[5], 5), None);
        assert_eq!(next_after(&[], 5), None);
    }
}
