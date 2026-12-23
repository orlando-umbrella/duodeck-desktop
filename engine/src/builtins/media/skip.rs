//! Jumps the playing podcast, audiobook or song forward or back by some seconds. macOS scripts Music and Spotify (like
//! the scrub dial); Windows asks the system media session, which any player that shows in the volume flyout answers.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "skip",
    name: "Skip back or forward",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"seconds","type":"number","label":"Seconds (minus goes back)","min":-300,"max":300,"step":5,"default":15}],"Icon":"fast-forward"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

fn seconds(settings: &Value) -> Result<i64> {
    match super::exec::int(settings, "seconds", 15, -300, 300)? {
        0 => bail!("seconds must not be 0"),
        n => Ok(n),
    }
}

#[cfg(windows)]
const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $type) { $task = $asTask.MakeGenericMethod($type).Invoke($null, @($op)); $task.Wait(-1) | Out-Null; $task.Result }
$manager = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType = WindowsRuntime]
$manager = Await ($manager::RequestAsync()) ($manager)
$session = $manager.GetCurrentSession()
if (-not $session) { Write-Error 'nothing is playing'; exit 2 }
$time = $session.GetTimelineProperties()
$ticks = $time.Position.Ticks
if ($session.GetPlaybackInfo().PlaybackStatus -eq 4) { $ticks += ([DateTimeOffset]::UtcNow - $time.LastUpdatedTime).Ticks }
$ticks += [int64]$env:DUODECK_SKIP * 10000000
$ticks = [Math]::Max($time.StartTime.Ticks, [Math]::Min($ticks, $time.EndTime.Ticks))
if (-not (Await ($session.TryChangePlaybackPositionAsync($ticks)) ([bool]))) { exit 3 }
"#;

async fn run(settings: &Value) -> Result<()> {
    let delta = seconds(settings)?;
    #[cfg(target_os = "macos")]
    {
        crate::knobs::seek(delta).await
    }
    #[cfg(windows)]
    {
        let delta = delta.to_string();
        super::exec::powershell(
            SCRIPT,
            &[("DUODECK_SKIP", delta.as_str())],
            std::time::Duration::from_secs(20),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = delta;
        bail!("computer actions require macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn seconds_default_to_fifteen_and_never_zero() {
        assert_eq!(super::seconds(&json!({})).unwrap(), 15);
        assert_eq!(super::seconds(&json!({"seconds":-30})).unwrap(), -30);
        for bad in [
            json!({"seconds":0}),
            json!({"seconds":301}),
            json!({"seconds":"9"}),
        ] {
            assert!(super::seconds(&bad).is_err());
        }
    }
}
