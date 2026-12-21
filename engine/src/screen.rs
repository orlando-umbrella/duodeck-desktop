//! Live Mac screen capture (ScreenCaptureKit) and hardware H.264 encoding (VideoToolbox).
//!
//! Video frames are encoded as Annex-B H.264 access units and framed in a 20-byte big-endian
//! binary WebSocket header (see `docs/PROTOCOL.md`, "Screen streaming (v1)").
use crate::{host::Sender, security::CodedError};
use anyhow::Result;
use serde_json::{Value, json};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::mpsc;

fn coded(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    CodedError {
        code,
        message: message.into(),
    }
    .into()
}

pub const PROTOCOL_VERSION: u32 = 1;
#[cfg(any(target_os = "macos", test))]
pub const VIDEO_MAGIC: u8 = 0x44; // 'D'
#[cfg(any(target_os = "macos", test))]
pub const VIDEO_KIND_V1: u8 = 0x01;
#[cfg(any(target_os = "macos", test))]
pub const FLAG_KEYFRAME: u8 = 0x01;
#[cfg(any(target_os = "macos", test))]
pub const CODEC_H264: u8 = 0x01;
#[cfg(any(target_os = "macos", test))]
pub const HEADER_LEN: usize = 20;

pub const MIN_WIDTH: u32 = 320;
pub const MAX_WIDTH: u32 = 1920;
pub const MIN_HEIGHT: u32 = 200;
pub const MAX_HEIGHT: u32 = 1200;
pub const MIN_FPS: u32 = 5;
pub const MAX_FPS: u32 = 30;
pub const MIN_BITRATE_KBPS: u32 = 500;
pub const MAX_BITRATE_KBPS: u32 = 12_000;
/// Cap concurrent screen streams (1 per device, at most 2 globally).
pub const MAX_CONCURRENT_STREAMS: usize = 2;

static ACTIVE_STREAMS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static DEVICE_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-device async mutex so cross-socket reconnects wait for the prior socket's
/// `spawn_blocking` teardown to finish before acquiring `StreamGuard` (R3-2).
pub fn device_lock(device_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = DEVICE_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(device_id.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

struct StreamGuard {
    device_id: String,
}

impl StreamGuard {
    fn acquire(device_id: &str) -> Result<Self> {
        let mut active = ACTIVE_STREAMS.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains(device_id) {
            return Err(coded(
                "busy",
                "a screen stream is already active for this device",
            ));
        }
        if active.len() >= MAX_CONCURRENT_STREAMS {
            return Err(coded("busy", "too many screen streams active"));
        }
        active.insert(device_id.to_owned());
        Ok(Self {
            device_id: device_id.to_owned(),
        })
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE_STREAMS.lock().unwrap_or_else(|e| e.into_inner());
        active.remove(&self.device_id);
    }
}

/// Capability object advertised in `engine.info` (`null` where unsupported).
pub fn capability() -> Value {
    if is_supported() {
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

#[cfg(target_os = "macos")]
pub fn is_supported() -> bool {
    macos::is_supported()
}

#[cfg(not(target_os = "macos"))]
pub fn is_supported() -> bool {
    false
}

/// Validated and clamped parameters for `screen.start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// When true, omit the OS cursor from video frames and emit `screen.cursor` events instead.
    pub client_cursor: bool,
}

impl StreamConfig {
    pub fn parse(params: &Value) -> Result<Self> {
        let version = params["version"]
            .as_u64()
            .unwrap_or(PROTOCOL_VERSION as u64);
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
        let width = clamp_even(
            params["width"].as_u64().unwrap_or(1280),
            MIN_WIDTH,
            MAX_WIDTH,
        );
        let height = clamp_even(
            params["height"].as_u64().unwrap_or(800),
            MIN_HEIGHT,
            MAX_HEIGHT,
        );
        let fps = (params["fps"].as_u64().unwrap_or(30) as u32).clamp(MIN_FPS, MAX_FPS);
        let bitrate_kbps = (params["bitrateKbps"].as_u64().unwrap_or(4000) as u32)
            .clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        let client_cursor = matches!(params["cursor"].as_str(), Some("client"));
        Ok(Self {
            width,
            height,
            fps,
            bitrate_kbps,
            client_cursor,
        })
    }
}

/// Builds a `screen.cursor` event message with normalised 0..1 coordinates for `stream_gen`.
#[cfg(any(target_os = "macos", test))]
pub fn cursor_event(stream_gen: u16, x: f64, y: f64, visible: bool) -> Value {
    let norm = |v: f64| {
        let c = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        (c * 10_000.0).round() / 10_000.0
    };
    json!({
        "type": "screen.cursor",
        "data": {
            "streamGen": stream_gen,
            "x": norm(x),
            "y": norm(y),
            "visible": visible,
        }
    })
}

#[cfg(any(target_os = "macos", test))]
/// One binary video frame sent over the phone WebSocket (20-byte BE header + Annex-B payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub flags: u8,
    pub codec: u8,
    pub stream_gen: u16,
    pub seq: u16,
    pub width: u16,
    pub height: u16,
    pub pts_us: u64,
    pub payload: Vec<u8>,
}

#[cfg(any(target_os = "macos", test))]
impl VideoFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.push(VIDEO_MAGIC);
        out.push(VIDEO_KIND_V1);
        out.push(self.flags);
        out.push(self.codec);
        out.extend_from_slice(&self.stream_gen.to_be_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.pts_us.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    #[cfg(test)] // the engine only encodes; tests decode to check the header
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_LEN {
            anyhow::bail!("video frame shorter than {HEADER_LEN}-byte header");
        }
        if bytes[0] != VIDEO_MAGIC {
            anyhow::bail!("unexpected video frame magic: 0x{:02x}", bytes[0]);
        }
        if bytes[1] != VIDEO_KIND_V1 {
            anyhow::bail!("unsupported video frame kind: {}", bytes[1]);
        }
        Ok(Self {
            flags: bytes[2],
            codec: bytes[3],
            stream_gen: u16::from_be_bytes([bytes[4], bytes[5]]),
            seq: u16::from_be_bytes([bytes[6], bytes[7]]),
            width: u16::from_be_bytes([bytes[8], bytes[9]]),
            height: u16::from_be_bytes([bytes[10], bytes[11]]),
            pts_us: u64::from_be_bytes([
                bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18],
                bytes[19],
            ]),
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

fn terminal_error_for(state: i32) -> Option<(&'static str, &'static str)> {
    match state {
        1 => Some(("screen_locked", "Unlock the Mac to view its screen")),
        2 => Some((
            "screen_recording_required",
            "Allow DuoDeck in System Settings > Privacy & Security > Screen & System Audio Recording",
        )),
        3 | 4 => Some(("stream_failed", "Screen capture stopped")),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{
        ffi::{CStr, c_char, c_void},
        sync::{
            Once,
            atomic::{AtomicBool, AtomicI32, AtomicU16, Ordering},
        },
    };

    unsafe extern "C" {
        fn duodeck_screen_is_supported() -> bool;
        fn duodeck_screen_permission_check() -> bool;
        fn duodeck_screen_permission_request() -> bool;
        fn duodeck_screen_is_locked() -> bool;
        fn duodeck_screen_start(
            max_width: u32,
            max_height: u32,
            fps: u32,
            bitrate_kbps: u32,
            shows_cursor: bool,
            on_frame: extern "C" fn(*mut c_void, *const u8, usize, bool, u16, u16, u64),
            on_state: extern "C" fn(*mut c_void, i32, *const c_char),
            on_cursor: Option<extern "C" fn(*mut c_void, f64, f64, bool)>,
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

    pub fn is_supported() -> bool {
        unsafe { duodeck_screen_is_supported() }
    }

    static SCREEN_RECORDING: AtomicBool = AtomicBool::new(false);
    static SAMPLER: Once = Once::new();

    /// Background sampler so `CGPreflightScreenCaptureAccess` never runs on a socket loop.
    pub fn permission() -> bool {
        SAMPLER.call_once(|| {
            SCREEN_RECORDING.store(
                unsafe { duodeck_screen_permission_check() },
                Ordering::Relaxed,
            );
            std::thread::Builder::new()
                .name("screen-perm".into())
                .spawn(|| {
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        SCREEN_RECORDING.store(
                            unsafe { duodeck_screen_permission_check() },
                            Ordering::Relaxed,
                        );
                    }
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
        dead_tx: mpsc::UnboundedSender<u16>,
        stream_gen: u16,
        seq: AtomicU16,
        need_keyframe: AtomicBool,
        keyframe_requested: AtomicBool,
        /// -1 while live; >= 1 once `on_state` reported a terminal state (N3).
        terminal_state: AtomicI32,
        handle_ref: std::sync::atomic::AtomicPtr<c_void>,
    }

    impl CallbackCtx {
        fn maybe_request_recovery(&self) {
            if self.need_keyframe.load(Ordering::Acquire)
                && self.video_tx.capacity() >= 2
                && !self.keyframe_requested.swap(true, Ordering::AcqRel)
            {
                let handle = self.handle_ref.load(Ordering::Acquire);
                if !handle.is_null() {
                    unsafe { duodeck_screen_request_keyframe(handle) };
                }
            }
        }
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
        if !is_keyframe && ctx.need_keyframe.load(Ordering::Acquire) {
            ctx.maybe_request_recovery();
            return;
        }
        let payload = unsafe { std::slice::from_raw_parts(data, len) };
        let seq = ctx.seq.fetch_add(1, Ordering::Relaxed);
        let frame = VideoFrame {
            flags: if is_keyframe { FLAG_KEYFRAME } else { 0 },
            codec: CODEC_H264,
            stream_gen: ctx.stream_gen,
            seq,
            width,
            height,
            pts_us,
            payload: payload.to_vec(),
        };
        match ctx.video_tx.try_send(frame.encode()) {
            Ok(()) => {
                if is_keyframe {
                    ctx.need_keyframe.store(false, Ordering::Release);
                    ctx.keyframe_requested.store(false, Ordering::Release);
                }
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                ctx.need_keyframe.store(true, Ordering::Release);
                ctx.keyframe_requested.store(false, Ordering::Release);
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
            unsafe { CStr::from_ptr(message) }
                .to_str()
                .ok()
                .map(str::to_owned)
        };
        if state != 0 {
            ctx.terminal_state.store(state, Ordering::Release);
        }
        let mut data = json!({ "state": name });
        if let Some(m) = msg {
            data["message"] = json!(m);
        }
        let _ = ctx
            .json_tx
            .send(json!({ "type": "screen.state", "data": data }));
        if state != 0 {
            let _ = ctx.dead_tx.send(ctx.stream_gen);
        }
    }

    extern "C" fn on_cursor(ctx: *mut c_void, x: f64, y: f64, visible: bool) {
        if ctx.is_null() {
            return;
        }
        let ctx = unsafe { &*(ctx as *const CallbackCtx) };
        let _ = ctx
            .json_tx
            .send(cursor_event(ctx.stream_gen, x, y, visible));
    }

    pub struct NativeStream {
        handle: *mut c_void,
        ctx: *mut CallbackCtx,
    }

    // SAFETY: NativeStream owns an Objective-C object whose stop/keyframe calls are serialized safely.
    unsafe impl Send for NativeStream {}

    impl NativeStream {
        pub fn start(
            stream_gen: u16,
            cfg: &StreamConfig,
            video_tx: mpsc::Sender<Vec<u8>>,
            json_tx: Sender,
            dead_tx: mpsc::UnboundedSender<u16>,
        ) -> Result<(Self, u16, u16)> {
            if !is_supported() {
                return Err(coded(
                    "unsupported_os",
                    "ScreenCaptureKit is unavailable on this macOS version",
                ));
            }
            let granted = unsafe { duodeck_screen_permission_check() };
            SCREEN_RECORDING.store(granted, Ordering::Relaxed);
            if !granted {
                return Err(coded(
                    "screen_recording_required",
                    "Allow DuoDeck in System Settings > Privacy & Security > Screen & System Audio Recording",
                ));
            }
            if is_locked() {
                return Err(coded("screen_locked", "Unlock the Mac to view its screen"));
            }

            let ctx = Box::into_raw(Box::new(CallbackCtx {
                video_tx,
                json_tx,
                dead_tx,
                stream_gen,
                seq: AtomicU16::new(0),
                need_keyframe: AtomicBool::new(false),
                keyframe_requested: AtomicBool::new(false),
                terminal_state: AtomicI32::new(-1),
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
                    !cfg.client_cursor,
                    on_frame,
                    on_state,
                    if cfg.client_cursor {
                        Some(on_cursor)
                    } else {
                        None
                    },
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
                } else if !unsafe { duodeck_screen_permission_check() } {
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

        /// Called after the writer drains a video frame so a static desktop still recovers from backpressure (N4).
        pub fn poll_recovery(&self) {
            if !self.ctx.is_null() {
                unsafe { (*self.ctx).maybe_request_recovery() };
            }
        }

        pub fn terminal_state(&self) -> i32 {
            if self.ctx.is_null() {
                -1
            } else {
                unsafe { (*self.ctx).terminal_state.load(Ordering::Acquire) }
            }
        }
    }

    impl Drop for NativeStream {
        fn drop(&mut self) {
            if !self.handle.is_null() {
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

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct MockStartBehavior {
    pub dropped: std::sync::Arc<AtomicBool>,
    pub start_delay: Option<std::time::Duration>,
    pub drop_delay: Option<std::time::Duration>,
    pub terminal_state: i32,
    pub initial_idr: bool,
    pub initial_cursor: Option<(f64, f64, bool)>,
}

#[cfg(test)]
impl MockStartBehavior {
    pub fn simple(dropped: std::sync::Arc<AtomicBool>) -> Self {
        Self {
            dropped,
            start_delay: None,
            drop_delay: None,
            terminal_state: -1,
            initial_idr: false,
            initial_cursor: None,
        }
    }
}

#[cfg(test)]
static MOCK_START_HOOK: LazyLock<Mutex<HashMap<String, MockStartBehavior>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Serializes tests that exercise global screen stream state (`ACTIVE_STREAMS` / `MOCK_START_HOOK`).
#[cfg(test)]
pub(crate) static SCREEN_TEST_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

#[cfg(test)]
pub(crate) fn set_mock_start_hook(device_id: &str, behavior: Option<MockStartBehavior>) {
    let mut map = MOCK_START_HOOK.lock().unwrap();
    match behavior {
        Some(b) => {
            map.insert(device_id.to_owned(), b);
        }
        None => {
            map.remove(device_id);
        }
    }
}

enum Backend {
    #[cfg(target_os = "macos")]
    Mac(macos::NativeStream),
    #[cfg(test)]
    Mock {
        dropped: std::sync::Arc<AtomicBool>,
        drop_delay: Option<std::time::Duration>,
        terminal_state: i32,
    },
    #[cfg(all(not(target_os = "macos"), not(test)))]
    #[allow(dead_code)]
    Unsupported,
}

/// Active screen stream owned by one phone WebSocket session.
/// `backend` is declared before `_guard` so native teardown completes BEFORE `StreamGuard` releases the slot.
pub struct ScreenSession {
    pub stream_id: String,
    pub device_id: String,
    pub stream_gen: u16,
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    pub client_cursor: bool,
    backend: Backend,
    _guard: StreamGuard,
}

impl Drop for ScreenSession {
    fn drop(&mut self) {
        #[cfg(test)]
        match &self.backend {
            Backend::Mock {
                dropped,
                drop_delay,
                ..
            } => {
                if let Some(d) = drop_delay {
                    std::thread::sleep(*d);
                }
                dropped.store(true, Ordering::SeqCst);
            }
            #[cfg(target_os = "macos")]
            Backend::Mac(_) => {}
        }
    }
}

impl ScreenSession {
    /// Starts capture with a fresh bounded video channel (N7) so frames never cross stream generations.
    pub fn start(
        device_id: &str,
        stream_gen: u16,
        cfg: &StreamConfig,
        json_tx: Sender,
        dead_tx: mpsc::UnboundedSender<u16>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>)> {
        let guard = StreamGuard::acquire(device_id)?;
        let (video_tx, video_rx) = mpsc::channel::<Vec<u8>>(4);
        #[cfg(test)]
        if let Some(mock) = MOCK_START_HOOK.lock().unwrap().get(device_id).cloned() {
            if let Some(d) = mock.start_delay {
                std::thread::sleep(d);
            }
            if mock.initial_idr {
                let idr = VideoFrame {
                    flags: FLAG_KEYFRAME,
                    codec: CODEC_H264,
                    stream_gen,
                    seq: 0,
                    width: cfg.width as u16,
                    height: cfg.height as u16,
                    pts_us: 1,
                    payload: vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e],
                };
                let _ = video_tx.try_send(idr.encode());
            }
            if cfg.client_cursor
                && let Some((cx, cy, vis)) = mock.initial_cursor
            {
                let _ = json_tx.send(cursor_event(stream_gen, cx, cy, vis));
            }
            return Ok((
                Self {
                    stream_id: uuid::Uuid::new_v4().to_string(),
                    device_id: device_id.to_owned(),
                    stream_gen,
                    width: cfg.width as u16,
                    height: cfg.height as u16,
                    fps: cfg.fps,
                    client_cursor: cfg.client_cursor,
                    backend: Backend::Mock {
                        dropped: mock.dropped,
                        drop_delay: mock.drop_delay,
                        terminal_state: mock.terminal_state,
                    },
                    _guard: guard,
                },
                video_rx,
            ));
        }
        #[cfg(target_os = "macos")]
        {
            let (native, width, height) =
                macos::NativeStream::start(stream_gen, cfg, video_tx, json_tx, dead_tx)?;
            Ok((
                Self {
                    stream_id: uuid::Uuid::new_v4().to_string(),
                    device_id: device_id.to_owned(),
                    stream_gen,
                    width,
                    height,
                    fps: cfg.fps,
                    client_cursor: cfg.client_cursor,
                    backend: Backend::Mac(native),
                    _guard: guard,
                },
                video_rx,
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (stream_gen, cfg, video_tx, video_rx, json_tx, dead_tx, guard);
            Err(coded(
                "unsupported_os",
                "screen streaming is only available on macOS",
            ))
        }
    }

    pub fn request_keyframe(&self) {
        match &self.backend {
            #[cfg(target_os = "macos")]
            Backend::Mac(native) => native.request_keyframe(),
            #[cfg(test)]
            Backend::Mock { .. } => {}
            #[cfg(all(not(target_os = "macos"), not(test)))]
            Backend::Unsupported => {}
        }
    }

    pub fn poll_recovery(&self) {
        match &self.backend {
            #[cfg(target_os = "macos")]
            Backend::Mac(native) => native.poll_recovery(),
            #[cfg(test)]
            Backend::Mock { .. } => {}
            #[cfg(all(not(target_os = "macos"), not(test)))]
            Backend::Unsupported => {}
        }
    }

    pub fn terminal_error(&self) -> Option<(&'static str, &'static str)> {
        let state = match &self.backend {
            #[cfg(target_os = "macos")]
            Backend::Mac(native) => native.terminal_state(),
            #[cfg(test)]
            Backend::Mock { terminal_state, .. } => *terminal_state,
            #[cfg(all(not(target_os = "macos"), not(test)))]
            Backend::Unsupported => -1,
        };
        terminal_error_for(state)
    }

    pub fn start_result(&self) -> Value {
        let mut res = json!({
            "streamId": self.stream_id,
            "streamGen": self.stream_gen,
            "codec": "h264",
            "width": self.width,
            "height": self.height,
            "fps": self.fps,
        });
        if self.client_cursor {
            res["cursor"] = json!("client");
        }
        res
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
            stream_gen: 7,
            seq: 42,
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
        assert!(VideoFrame::decode(&[0u8; 16]).is_err());
        let mut bad_magic = VideoFrame {
            flags: 0,
            codec: CODEC_H264,
            stream_gen: 1,
            seq: 0,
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
        assert_eq!(cfg.width, 1280);
        assert_eq!(cfg.height, MIN_HEIGHT);
        assert_eq!(cfg.fps, MAX_FPS);
        assert_eq!(cfg.bitrate_kbps, MAX_BITRATE_KBPS);
        assert!(!cfg.client_cursor);

        let with_cursor = StreamConfig::parse(&json!({
            "version": 1,
            "cursor": "client"
        }))
        .unwrap();
        assert!(with_cursor.client_cursor);

        let embedded = StreamConfig::parse(&json!({
            "version": 1,
            "cursor": "embedded"
        }))
        .unwrap();
        assert!(!embedded.client_cursor);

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

    #[test]
    fn stream_guard_enforces_per_device_and_global_caps() {
        let _lock = SCREEN_TEST_LOCK.blocking_lock();
        let g1 = StreamGuard::acquire("cap-dev-1").unwrap();
        assert!(StreamGuard::acquire("cap-dev-1").is_err());
        let g2 = StreamGuard::acquire("cap-dev-2").unwrap();
        assert!(StreamGuard::acquire("cap-dev-3").is_err());
        drop(g1);
        let g3 = StreamGuard::acquire("cap-dev-3").unwrap();
        drop(g2);
        drop(g3);
    }

    #[test]
    fn cursor_event_clamps_and_rounds_coordinates() {
        let ev = cursor_event(5, 0.123456, 1.5, true);
        assert_eq!(ev["type"], "screen.cursor");
        assert_eq!(ev["data"]["streamGen"], 5);
        assert_eq!(ev["data"]["x"], 0.1235);
        assert_eq!(ev["data"]["y"], 1.0);
        assert_eq!(ev["data"]["visible"], true);

        let off = cursor_event(2, -0.2, f64::NAN, false);
        assert_eq!(off["data"]["x"], 0.0);
        assert_eq!(off["data"]["y"], 0.0);
        assert_eq!(off["data"]["visible"], false);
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
