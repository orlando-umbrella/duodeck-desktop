//! Windows: the system media session through PowerShell (the .NET bridge to the Windows Runtime), for skip and the
//! scrub dial. Any player that shows in the volume flyout answers. `mode` is `read`, `toggle` or `seek`.
use anyhow::{Result, bail};
use std::time::Duration;

const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $type) { $task = $asTask.MakeGenericMethod($type).Invoke($null, @($op)); $task.Wait(-1) | Out-Null; $task.Result }
$manager = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager, Windows.Media.Control, ContentType = WindowsRuntime]
$manager = Await ($manager::RequestAsync()) ($manager)
$session = $manager.GetCurrentSession()
if (-not $session) { '{}'; exit 0 }
$time = $session.GetTimelineProperties()
$playing = $session.GetPlaybackInfo().PlaybackStatus -eq 4
$ticks = $time.Position.Ticks
if ($playing) { $ticks += ([DateTimeOffset]::UtcNow - $time.LastUpdatedTime).Ticks }
if ($env:DUODECK_MODE -eq 'toggle') {
  Await ($session.TryTogglePlayPauseAsync()) ([bool]) | Out-Null
  $playing = -not $playing
} elseif ($env:DUODECK_MODE -eq 'seek') {
  $ticks += [int64]$env:DUODECK_SKIP * 10000000
  $ticks = [Math]::Max($time.StartTime.Ticks, [Math]::Min($ticks, $time.EndTime.Ticks))
  if (-not (Await ($session.TryChangePlaybackPositionAsync($ticks)) ([bool]))) { exit 3 }
}
@{ playing = $playing; position = ($ticks - $time.StartTime.Ticks) / 1e7; duration = ($time.EndTime.Ticks - $time.StartTime.Ticks) / 1e7 } | ConvertTo-Json -Compress
"#;

/// What the player says afterwards: `{}` when nothing is playing, else `{playing, position, duration}` (seconds).
pub async fn run(mode: &str, seconds: i64) -> Result<String> {
    if !matches!(mode, "read" | "toggle" | "seek") {
        bail!("unknown media mode");
    }
    let skip = seconds.to_string();
    super::exec::powershell(
        SCRIPT,
        &[("DUODECK_MODE", mode), ("DUODECK_SKIP", skip.as_str())],
        Duration::from_secs(20),
    )
    .await
}
