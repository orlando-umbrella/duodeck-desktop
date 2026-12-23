//! Live tile: how loud it is. Windows shows what the speakers are playing (no permission needed); macOS shows the
//! microphone, listened to for a moment at each reading (it asks for the Microphone permission, and the orange dot
//! flickers while it does).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "audio-level",
    name: "Audio level",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "waveform", "Live": "level"})
}

fn press(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async { Ok(()) })
}

/// 0..100 on a decibel scale: silence is 0, a full-scale signal is 100, and -60 dB and below is 0.
pub fn percent(peak: f64) -> u64 {
    ((20.0 * peak.max(1e-6).log10() + 60.0) / 60.0 * 100.0)
        .clamp(0.0, 100.0)
        .round() as u64
}

pub fn level_value(peak: Option<f64>) -> Value {
    match peak {
        Some(p) => {
            let level = percent(p);
            json!({"kind":"declared","live":"level","value":level,"number":level.to_string(),"unit":"%","detail":if cfg!(windows) { "Playing" } else { "Mic" }})
        }
        None => json!({"kind":"declared","live":"text","text":"Level","detail":"Unavailable"}),
    }
}

/// The loudest recent peak, 0..1, or `None` when this computer cannot say (no device, no permission).
pub async fn peak() -> Option<f64> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(crate::knobs::output_peak)
            .await
            .ok()?
            .ok()
    }
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(mac::mic_peak).await.ok()?.ok()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Result, bail};
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicU32, Ordering},
    };

    /// The loudest sample of the current reading, as the bits of an f32 (positive floats sort like their bits).
    static PEAK: AtomicU32 = AtomicU32::new(0);

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    #[repr(C)]
    struct Buffer {
        channels: u32,
        size: u32,
        data: *mut c_void,
    }
    #[repr(C)]
    struct BufferList {
        count: u32,
        buffers: [Buffer; 1],
    }
    type IoProc = extern "C" fn(
        u32,
        *const c_void,
        *const BufferList,
        *const c_void,
        *mut BufferList,
        *const c_void,
        *mut c_void,
    ) -> i32;

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioDeviceCreateIOProcID(
            device: u32,
            proc_: IoProc,
            client: *mut c_void,
            out: *mut Option<IoProc>,
        ) -> i32;
        fn AudioDeviceStart(device: u32, proc_id: Option<IoProc>) -> i32;
        fn AudioDeviceStop(device: u32, proc_id: Option<IoProc>) -> i32;
        fn AudioDeviceDestroyIOProcID(device: u32, proc_id: Option<IoProc>) -> i32;
    }

    extern "C" fn listen(
        _device: u32,
        _now: *const c_void,
        input: *const BufferList,
        _input_time: *const c_void,
        _output: *mut BufferList,
        _output_time: *const c_void,
        _client: *mut c_void,
    ) -> i32 {
        if input.is_null() {
            return 0;
        }
        // The input stream of the default device is 32-bit float.
        unsafe {
            let list = &*input;
            let buffers = std::slice::from_raw_parts(list.buffers.as_ptr(), list.count as usize);
            for buffer in buffers.iter().filter(|b| !b.data.is_null()) {
                let samples =
                    std::slice::from_raw_parts(buffer.data as *const f32, buffer.size as usize / 4);
                let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
                PEAK.fetch_max(peak.to_bits(), Ordering::Relaxed);
            }
        }
        0
    }

    /// Listens to the default microphone for 120 ms and returns its loudest sample, 0..1.
    pub fn mic_peak() -> Result<f64> {
        let address = Address {
            selector: u32::from_be_bytes(*b"dIn "),
            scope: u32::from_be_bytes(*b"glob"),
            element: 0,
        };
        let mut device = 0u32;
        let mut size = 4u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                1,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                (&mut device as *mut u32).cast(),
            )
        };
        if status != 0 || device == 0 {
            bail!("no microphone");
        }
        PEAK.store(0, Ordering::Relaxed);
        let mut id: Option<IoProc> = None;
        unsafe {
            if AudioDeviceCreateIOProcID(device, listen, std::ptr::null_mut(), &mut id) != 0 {
                bail!("cannot listen to the microphone");
            }
            let started = AudioDeviceStart(device, id) == 0;
            if started {
                std::thread::sleep(std::time::Duration::from_millis(120));
                AudioDeviceStop(device, id);
            }
            AudioDeviceDestroyIOProcID(device, id);
            if !started {
                bail!("the microphone did not start (permission?)");
            }
        }
        Ok(f64::from(f32::from_bits(PEAK.load(Ordering::Relaxed))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_decibels() {
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(0.0005), 0); // below -60 dB
        assert_eq!(percent(1.0), 100);
        assert_eq!(percent(0.1), 67); // -20 dB
        assert_eq!(percent(7.0), 100);
    }

    #[test]
    fn no_reading_is_a_plain_sentence() {
        assert_eq!(level_value(None)["live"], "text");
        assert_eq!(level_value(Some(1.0))["number"], "100");
    }
}
