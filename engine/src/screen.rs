//! Live Mac screen capture (ScreenCaptureKit) and hardware H.264 encoding (VideoToolbox).
//!
//! Video frames are encoded as Annex-B H.264 access units and framed in a 16-byte big-endian
//! binary WebSocket header (see `docs/PROTOCOL.md`, "Screen streaming (v1)").
use crate::{host::Sender, security::CodedError};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::mpsc;

fn coded(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    CodedError {
        code,
        message: message.into(),
    }
    .into()
}

pub const PROTOCOL_VERSION: u32 = 1;
pub const VIDEO_MAGIC: u8 = 0x44; // 'D'
pub const VIDEO_KIND_V1: u8 = 0x01;
pub const FLAG_KEYFRAME: u8 = 0x01;
pub const CODEC_H264: u8 = 0x01;
pub const HEADER_LEN: usize = 16;

pub const MIN_WIDTH: u32 = 320;
pub const MAX_WIDTH: u32 = 1920;
pub const MIN_HEIGHT: u32 = 200;
pub const MAX_HEIGHT: u32 = 1200;
pub const MIN_FPS: u32 = 5;
pub const MAX_FPS: u32 = 30;
pub const MIN_BITRATE_KBPS: u32 = 500;
pub const MAX_BITRATE_KBPS: u32 = 12_000;

/// Capability object advertised in `engine.info` (`null` on non-macOS targets).
pub fn capability() -> Value {
    if cfg!(target_os = "macos") {
        json!({
            "version": PROTOCOL_VERSION,
            "codecs": ["h264"],
            "maxWidth": MAX_WIDTH,
            "maxHeight": MAX_HEIGHT,
            "maxFps": MAX_FPS,
        })
    } else {
        Value::Null
    }
}

/// Validated and clamped parameters for `screen.start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

impl StreamConfig {
    pub fn parse(params: &Value) -> Result<Self> {
        let version = params["version"].as_u64().unwrap_or(PROTOCOL_VERSION as u64);
        if version != PROTOCOL_VERSION as u64 {
            return Err(coded(
                "unsupported_version",
                format!("unsupported screen stream version: {version}"),
            ));
        }
        let codec = params["codec"].as_str().unwrap_or("h264");
        if codec != "h264" {
            return Err(coded(
                "unsupported_codec",
                format!("unsupported video codec: {codec}"),
            ));
        }
        let clamp_even = |val: u64, lo: u32, hi: u32| -> u32 {
            let clamped = (val as u32).clamp(lo, hi);
            clamped & !1
        };
        let width = clamp_even(params["width"].as_u64().unwrap_or(1280), MIN_WIDTH, MAX_WIDTH);
        let height = clamp_even(
            params["height"].as_u64().unwrap_or(800),
            MIN_HEIGHT,
            MAX_HEIGHT,
        );
        let fps = (params["fps"].as_u64().unwrap_or(30) as u32).clamp(MIN_FPS, MAX_FPS);
        let bitrate_kbps = (params["bitrateKbps"].as_u64().unwrap_or(4000) as u32)
            .clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        Ok(Self {
            width,
            height,
            fps,
            bitrate_kbps,
        })
    }
}

/// One binary video frame sent over the phone WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub flags: u8,
    pub codec: u8,
    pub width: u16,
    pub height: u16,
    pub pts_us: u64,
    pub payload: Vec<u8>,
}

impl VideoFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.push(VIDEO_MAGIC);
        out.push(VIDEO_KIND_V1);
        out.push(self.flags);
        out.push(self.codec);
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.pts_us.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_LEN {
            bail!("video frame shorter than {HEADER_LEN}-byte header");
        }
        if bytes[0] != VIDEO_MAGIC {
            bail!("unexpected video frame magic: 0x{:02x}", bytes[0]);
        }
        if bytes[1] != VIDEO_KIND_V1 {
            bail!("unsupported video frame kind: {}", bytes[1]);
        }
        Ok(Self {
            flags: bytes[2],
            codec: bytes[3],
            width: u16::from_be_bytes([bytes[4], bytes[5]]),
            height: u16::from_be_bytes([bytes[6], bytes[7]]),
            pts_us: u64::from_be_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]),
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{
        ffi::{CStr, c_char, c_void},
        sync::{Once, atomic::AtomicBool},
    };

    unsafe extern "C" {
        fn duodeck_screen_permission_check() -> bool;
        fn duodeck_screen_permission_request() -> bool;
        fn duodeck_screen_is_locked() -> bool;
        fn duodeck_screen_start(
            max_width: u32,
            max_height: u32,
            fps: u32,
            bitrate_kbps: u32,
            on_frame: extern "C" fn(*mut c_void, *const u8, usize, bool, u16, u16, u64),
            on_state: extern "C" fn(*mut c_void, i32, *const c_char),
            ctx: *mut c_void,
            out_width: *mut u16,
            out_height: *mut u16,
            err_buf: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        fn duodeck_screen_request_keyframe(handle: *mut c_void);
        fn duodeck_screen_stop(handle: *mut c_void);
        #[cfg(test)]
        pub(super) fn duodeck_screen_test_encoder(
            width: u32,
            height: u32,
            fps: u32,
            bitrate_kbps: u32,
        ) -> i32;
    }

    static SCREEN_RECORDING: AtomicBool = AtomicBool::new(false);
    static SAMPLER: Once = Once::new();

    /// Background sampler so `CGPreflightScreenCaptureAccess` never runs on a socket loop.
    pub fn permission() -> bool {
        SAMPLER.call_once(|| {
            SCREEN_RECORDING.store(unsafe { duodeck_screen_permission_check() }, Ordering::Relaxed);
            std::thread::Builder::new()
                .name("screen-perm".into())
                .spawn(|| loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    SCREEN_RECORDING
                        .store(unsafe { duodeck_screen_permission_check() }, Ordering::Relaxed);
                })
                .ok();
        });
        SCREEN_RECORDING.load(Ordering::Relaxed)
    }

    pub fn permission_sample() -> bool {
        SCREEN_RECORDING.load(Ordering::Relaxed)
    }

    pub fn request_permission() -> bool {
        let ok = unsafe { duodeck_screen_permission_request() };
        SCREEN_RECORDING.store(ok, Ordering::Relaxed);
        ok
    }

    pub fn is_locked() -> bool {
        unsafe { duodeck_screen_is_locked() }
    }

    struct CallbackCtx {
        video_tx: mpsc::Sender<Vec<u8>>,
        json_tx: Sender,
        need_keyframe: Arc<AtomicBool>,
        handle_ref: std::sync::atomic::AtomicPtr<c_void>,
    }

    extern "C" fn on_frame(
        ctx: *mut c_void,
        data: *const u8,
        len: usize,
        is_keyframe: bool,
        width: u16,
        height: u16,
        pts_us: u64,
    ) {
        if ctx.is_null() || data.is_null() || len == 0 {
            return;
        }
        let ctx = unsafe { &*(ctx as *const CallbackCtx) };
        // If we dropped a previous frame due to backpressure, skip delta frames until an IDR arrives.
        if !is_keyframe && ctx.need_keyframe.load(Ordering::Acquire) {
            return;
        }
        let payload = unsafe { std::slice::from_raw_parts(data, len) };
        let frame = VideoFrame {
            flags: if is_keyframe { FLAG_KEYFRAME } else { 0 },
            codec: CODEC_H264,
            width,
            height,
            pts_us,
            payload: payload.to_vec(),
        };
        match ctx.video_tx.try_send(frame.encode()) {
            Ok(()) => {
                if is_keyframe {
                    ctx.need_keyframe.store(false, Ordering::Release);
                }
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Network backed up: drop this frame and request a fresh IDR once space opens.
                ctx.need_keyframe.store(true, Ordering::Release);
                let handle = ctx.handle_ref.load(Ordering::Acquire);
                if !handle.is_null() {
                    unsafe { duodeck_screen_request_keyframe(handle) };
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    extern "C" fn on_state(ctx: *mut c_void, state: i32, message: *const c_char) {
        if ctx.is_null() {
            return;
        }
        let ctx = unsafe { &*(ctx as *const CallbackCtx) };
        let name = match state {
            0 => "streaming",
            1 => "locked",
            2 => "permission_required",
            3 => "stopped",
            _ => "error",
        };
        let msg = if message.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(message) }.to_str().ok().map(str::to_owned)
        };
        let mut data = json!({ "state": name });
        if let Some(m) = msg {
            data["message"] = json!(m);
        }
        let _ = ctx.json_tx.send(json!({ "type": "screen.state", "data": data }));
    }

    pub struct NativeStream {
        handle: *mut c_void,
        ctx: *mut CallbackCtx,
    }

    // SAFETY: NativeStream owns an Objective-C object whose stop/keyframe calls are thread-safe.
    unsafe impl Send for NativeStream {}

    impl NativeStream {
        pub fn start(
            cfg: &StreamConfig,
            video_tx: mpsc::Sender<Vec<u8>>,
            json_tx: Sender,
        ) -> Result<(Self, u16, u16)> {
            if !permission() {
                return Err(coded(
                    "screen_recording_required",
                    "Allow DuoDeck in System Settings > Privacy & Security > Screen & System Audio Recording",
                ));
            }
            if is_locked() {
                return Err(coded(
                    "screen_locked",
                    "Unlock the Mac to view its screen",
                ));
            }

            let ctx = Box::into_raw(Box::new(CallbackCtx {
                video_tx,
                json_tx,
                need_keyframe: Arc::new(AtomicBool::new(false)),
                handle_ref: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            }));
            let mut out_w: u16 = 0;
            let mut out_h: u16 = 0;
            let mut err_buf = [0 as c_char; 256];
            let handle = unsafe {
                duodeck_screen_start(
                    cfg.width,
                    cfg.height,
                    cfg.fps,
                    cfg.bitrate_kbps,
                    on_frame,
                    on_state,
                    ctx as *mut c_void,
                    &mut out_w,
                    &mut out_h,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if handle.is_null() {
                unsafe { drop(Box::from_raw(ctx)) };
                let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                let code = if is_locked() {
                    "screen_locked"
                } else if !permission() {
                    "screen_recording_required"
                } else {
                    "stream_failed"
                };
                return Err(coded(code, msg));
            }
            unsafe { (*ctx).handle_ref.store(handle, Ordering::Release) };
            Ok((Self { handle, ctx }, out_w, out_h))
        }

        pub fn request_keyframe(&self) {
            if !self.handle.is_null() {
                unsafe { duodeck_screen_request_keyframe(self.handle) };
            }
        }
    }

    impl Drop for NativeStream {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // `duodeck_screen_stop` stops SCStream and invalidates VTCompressionSession synchronously,
                // guaranteeing no further callbacks fire before we free `ctx`.
                unsafe { duodeck_screen_stop(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx.is_null() {
                unsafe { drop(Box::from_raw(self.ctx)) };
                self.ctx = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn screen_recording() -> bool {
    macos::permission()
}

#[cfg(not(target_os = "macos"))]
pub fn screen_recording() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub fn screen_recording_sample() -> bool {
    macos::permission_sample()
}

#[cfg(not(target_os = "macos"))]
pub fn screen_recording_sample() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub fn request_screen_recording() -> bool {
    macos::request_permission()
}

#[cfg(not(target_os = "macos"))]
pub fn request_screen_recording() -> bool {
    false
}

/// Active screen stream owned by one phone WebSocket session. Dropping it stops capture.
pub struct ScreenSession {
    pub stream_id: String,
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    #[cfg(target_os = "macos")]
    native: macos::NativeStream,
}

impl ScreenSession {
    #[cfg(target_os = "macos")]
    pub fn start(
        cfg: &StreamConfig,
        video_tx: mpsc::Sender<Vec<u8>>,
        json_tx: Sender,
    ) -> Result<Self> {
        let (native, width, height) = macos::NativeStream::start(cfg, video_tx, json_tx)?;
        Ok(Self {
            stream_id: uuid::Uuid::new_v4().to_string(),
            width,
            height,
            fps: cfg.fps,
            native,
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn start(
        _cfg: &StreamConfig,
        _video_tx: mpsc::Sender<Vec<u8>>,
        _json_tx: Sender,
    ) -> Result<Self> {
        Err(coded("unsupported_os", "screen streaming is only available on macOS"))
    }

    pub fn request_keyframe(&self) {
        #[cfg(target_os = "macos")]
        self.native.request_keyframe();
    }

    pub fn start_result(&self) -> Value {
        json!({
            "streamId": self.stream_id,
            "codec": "h264",
            "width": self.width,
            "height": self.height,
            "fps": self.fps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_frame_binary_round_trip() {
        let frame = VideoFrame {
            flags: FLAG_KEYFRAME,
            codec: CODEC_H264,
            width: 1280,
            height: 800,
            pts_us: 123_456_789,
            payload: vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e],
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), HEADER_LEN + frame.payload.len());
        assert_eq!(encoded[0], VIDEO_MAGIC);
        assert_eq!(encoded[1], VIDEO_KIND_V1);
        assert_eq!(encoded[2], FLAG_KEYFRAME);
        assert_eq!(encoded[3], CODEC_H264);
        let decoded = VideoFrame::decode(&encoded).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn video_frame_rejects_short_or_bad_header() {
        assert!(VideoFrame::decode(&[0u8; 8]).is_err());
        let mut bad_magic = VideoFrame {
            flags: 0,
            codec: CODEC_H264,
            width: 640,
            height: 480,
            pts_us: 0,
            payload: vec![1, 2, 3],
        }
        .encode();
        bad_magic[0] = 0x99;
        assert!(VideoFrame::decode(&bad_magic).is_err());
    }

    #[test]
    fn stream_config_clamps_and_validates() {
        let cfg = StreamConfig::parse(&json!({
            "version": 1,
            "width": 1281,
            "height": 100,
            "fps": 120,
            "bitrateKbps": 999999,
            "codec": "h264"
        }))
        .unwrap();
        assert_eq!(cfg.width, 1280); // rounded down to even
        assert_eq!(cfg.height, MIN_HEIGHT);
        assert_eq!(cfg.fps, MAX_FPS);
        assert_eq!(cfg.bitrate_kbps, MAX_BITRATE_KBPS);

        // Unsupported version and codec return coded errors.
        let err = StreamConfig::parse(&json!({"version": 99})).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().map(|e| e.code),
            Some("unsupported_version")
        );
        let err = StreamConfig::parse(&json!({"version": 1, "codec": "vp9"})).unwrap_err();
        assert_eq!(
            err.downcast_ref::<CodedError>().map(|e| e.code),
            Some("unsupported_codec")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_h264_encoder_encodes_annex_b_keyframe() {
        let rc = unsafe { macos::duodeck_screen_test_encoder(640, 360, 30, 2000) };
        assert_eq!(
            rc, 0,
            "VideoToolbox H.264 encoder self-test failed with code {rc}"
        );
    }
}
