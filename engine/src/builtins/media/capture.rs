//! The computer's own camera and microphone: a webcam photo, a webcam video and an audio recording. Files go to the
//! Pictures folder (photos, videos) or Music (recordings). A video or recording starts on one press and stops on the
//! next. macOS asks for the Camera or Microphone permission on first use; Windows uses the system's camera and
//! microphone privacy switches.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const PHOTO: Builtin = Builtin {
    id: "webcam-photo",
    name: "Webcam photo",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(photo_form),
    run: Some(photo),
};
pub const VIDEO: Builtin = Builtin {
    id: "webcam-video",
    name: "Webcam video",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(video_form),
    run: Some(video),
};
pub const AUDIO: Builtin = Builtin {
    id: "audio-recording",
    name: "Audio recording",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(audio_form),
    run: Some(audio),
};

fn photo_form() -> Value {
    json!({"Icon":"camera"})
}
fn video_form() -> Value {
    json!({"Icon":"video-camera"})
}
fn audio_form() -> Value {
    json!({"Icon":"microphone"})
}
fn photo(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(take_photo())
}
fn video(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(record(Kind::Video))
}
fn audio(_: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(record(Kind::Audio))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Video,
    Audio,
}
impl Kind {
    fn extension(self) -> &'static str {
        match self {
            // Windows records MP4/M4A; the Mac's movie file output writes QuickTime.
            Kind::Video if cfg!(windows) => "mp4",
            Kind::Video => "mov",
            Kind::Audio => "m4a",
        }
    }
    fn folder(self) -> &'static str {
        match self {
            Kind::Video => "Pictures",
            Kind::Audio => "Music",
        }
    }
}

/// What the Mac's capture calls return, as a sentence.
#[cfg(target_os = "macos")]
fn mac_result(code: i32, what: &str) -> Result<()> {
    match code {
        0 => Ok(()),
        -1 => bail!(
            "allow {what} for DuoDeck in System Settings > Privacy & Security (or it is already in use)"
        ),
        -3 => bail!("this Mac has no camera"),
        _ => bail!("the {what} did not start"),
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn duodeck_photo(path: *const std::ffi::c_char) -> i32;
    fn duodeck_video_start(path: *const std::ffi::c_char) -> i32;
    fn duodeck_video_stop();
    fn duodeck_audio_start(path: *const std::ffi::c_char) -> i32;
    fn duodeck_audio_stop();
}

#[cfg(windows)]
const PREAMBLE: &str = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $type) { $task = $asTask.MakeGenericMethod($type).Invoke($null, @($op)); $task.Wait(-1) | Out-Null; $task.Result }
function AwaitAction($op) { $task = [System.WindowsRuntimeSystemExtensions]::AsTask($op); $task.Wait(-1) | Out-Null }
[Windows.Media.Capture.MediaCapture, Windows.Media.Capture, ContentType = WindowsRuntime] | Out-Null
[Windows.Media.Capture.MediaCaptureInitializationSettings, Windows.Media.Capture, ContentType = WindowsRuntime] | Out-Null
[Windows.Media.MediaProperties.ImageEncodingProperties, Windows.Media.MediaProperties, ContentType = WindowsRuntime] | Out-Null
[Windows.Media.MediaProperties.MediaEncodingProfile, Windows.Media.MediaProperties, ContentType = WindowsRuntime] | Out-Null
[Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime] | Out-Null
[Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime] | Out-Null
$settings = New-Object Windows.Media.Capture.MediaCaptureInitializationSettings
$settings.StreamingCaptureMode = [int]$env:DUODECK_MODE
$capture = New-Object Windows.Media.Capture.MediaCapture
AwaitAction ($capture.InitializeAsync($settings))
"#;

/// StreamingCaptureMode: 0 audio and video, 1 audio, 2 video.
#[cfg(windows)]
const PHOTO_SCRIPT: &str = r#"
Start-Sleep -Milliseconds 800
$stream = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
AwaitAction ($capture.CapturePhotoToStreamAsync([Windows.Media.MediaProperties.ImageEncodingProperties]::CreateJpeg(), $stream))
$stream.Seek(0)
$file = [System.IO.File]::Create($env:DUODECK_FILE)
[System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($stream).CopyTo($file)
$file.Close()
$capture.Dispose()
"#;

#[cfg(windows)]
const RECORD_SCRIPT: &str = r#"
[System.IO.File]::Create($env:DUODECK_FILE).Close()
$target = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:DUODECK_FILE)) ([Windows.Storage.StorageFile])
if ($env:DUODECK_MODE -eq '1') { $profile = [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateM4a([Windows.Media.MediaProperties.AudioEncodingQuality]::Medium) }
else { $profile = [Windows.Media.MediaProperties.MediaEncodingProfile]::CreateMp4([Windows.Media.MediaProperties.VideoEncodingQuality]::Auto) }
AwaitAction ($capture.StartRecordToStorageFileAsync($profile, $target))
while (-not (Test-Path $env:DUODECK_STOP)) { Start-Sleep -Milliseconds 200 }
AwaitAction ($capture.StopRecordAsync())
$capture.Dispose()
"#;

#[cfg(windows)]
async fn take_photo() -> Result<()> {
    let file = super::screenshot::capture_path(
        &super::screenshot::pictures()?,
        super::screenshot::stamp(),
        "jpg",
    );
    let script = format!("{PREAMBLE}{PHOTO_SCRIPT}");
    super::exec::powershell(
        &script,
        &[("DUODECK_MODE", "2"), ("DUODECK_FILE", file.as_str())],
        std::time::Duration::from_secs(60),
    )
    .await?;
    Ok(())
}

#[cfg(target_os = "macos")]
async fn take_photo() -> Result<()> {
    let file = std::ffi::CString::new(super::screenshot::capture_path(
        &super::screenshot::pictures()?,
        super::screenshot::stamp(),
        "png",
    ))?;
    let code = tokio::task::spawn_blocking(move || unsafe { duodeck_photo(file.as_ptr()) }).await?;
    mac_result(code, "the camera")
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn take_photo() -> Result<()> {
    bail!("computer actions require macOS or Windows")
}

/// Windows keeps the recorder as a PowerShell process that waits for its stop file.
#[cfg(windows)]
static RUNNING: std::sync::Mutex<Vec<(Kind, tokio::process::Child, String)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
async fn record(kind: Kind) -> Result<()> {
    let running = {
        let mut all = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        all.iter()
            .position(|(k, ..)| *k == kind)
            .map(|at| all.remove(at))
    };
    if let Some((_, mut child, stop)) = running {
        // The script ends its recording when the stop file appears.
        std::fs::write(&stop, b"")?;
        let done = tokio::time::timeout(std::time::Duration::from_secs(20), child.wait()).await;
        let _ = std::fs::remove_file(&stop);
        if done.is_err() {
            let _ = child.kill().await;
            bail!("the recording did not finish");
        }
        return Ok(());
    }
    let file = super::screenshot::capture_path(
        &super::screenshot::folder(kind.folder())?,
        super::screenshot::stamp(),
        kind.extension(),
    );
    let stop = format!("{file}.stop");
    let _ = std::fs::remove_file(&stop);
    let mode = if kind == Kind::Audio { "1" } else { "2" };
    let script = format!("{PREAMBLE}{RECORD_SCRIPT}");
    let child = super::exec::spawn_powershell(
        &script,
        &[
            ("DUODECK_MODE", mode),
            ("DUODECK_FILE", file.as_str()),
            ("DUODECK_STOP", stop.as_str()),
        ],
    )?;
    RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((kind, child, stop));
    Ok(())
}

#[cfg(target_os = "macos")]
async fn record(kind: Kind) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static VIDEO_ON: AtomicBool = AtomicBool::new(false);
    static AUDIO_ON: AtomicBool = AtomicBool::new(false);
    let on = if kind == Kind::Video {
        &VIDEO_ON
    } else {
        &AUDIO_ON
    };
    if on.swap(false, Ordering::SeqCst) {
        tokio::task::spawn_blocking(move || unsafe {
            if kind == Kind::Video {
                duodeck_video_stop()
            } else {
                duodeck_audio_stop()
            }
        })
        .await?;
        return Ok(());
    }
    let file = std::ffi::CString::new(super::screenshot::capture_path(
        &super::screenshot::folder(kind.folder())?,
        super::screenshot::stamp(),
        kind.extension(),
    ))?;
    let code = tokio::task::spawn_blocking(move || unsafe {
        if kind == Kind::Video {
            duodeck_video_start(file.as_ptr())
        } else {
            duodeck_audio_start(file.as_ptr())
        }
    })
    .await?;
    mac_result(
        code,
        if kind == Kind::Video {
            "the camera"
        } else {
            "the microphone"
        },
    )?;
    on.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn record(kind: Kind) -> Result<()> {
    let _ = (kind.extension(), kind.folder());
    bail!("computer actions require macOS or Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_where_people_look() {
        assert_eq!(Kind::Audio.folder(), "Music");
        assert_eq!(Kind::Video.folder(), "Pictures");
        assert_eq!(Kind::Audio.extension(), "m4a");
        assert_eq!(
            Kind::Video.extension(),
            if cfg!(windows) { "mp4" } else { "mov" }
        );
    }
}
