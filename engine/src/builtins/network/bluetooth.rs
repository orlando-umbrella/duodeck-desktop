//! Toggle or set Bluetooth radio power on Windows (WinRT `Radio`). macOS is skipped (private symbol).
use super::exec::parse_mode;
use crate::builtins::{Builtin, KEY};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "bluetooth",
    name: "Toggle Bluetooth",
    os: &["windows"],
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Mode",
            "default": "toggle",
            "options": [
                {"value": "toggle", "label": "Toggle"},
                {"value": "on", "label": "Turn on"},
                {"value": "off", "label": "Turn off"}
            ]
        }],
        "Icon": "bluetooth"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

#[cfg(windows)]
const WIN_BT_SCRIPT: &str = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $type) { $t = $asTaskGeneric.MakeGenericMethod($type).Invoke($null, @($op)); $t.Wait() | Out-Null; $t.Result }
[Windows.Devices.Radios.Radio,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
[Windows.Devices.Radios.RadioAccessStatus,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
[Windows.Devices.Radios.RadioState,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
$access = Await ([Windows.Devices.Radios.Radio]::RequestAccessAsync()) ([Windows.Devices.Radios.RadioAccessStatus])
if ($access -ne 'Allowed') { throw "Radio access denied: $access" }
$radios = Await ([Windows.Devices.Radios.Radio]::GetRadiosAsync()) ([System.Collections.Generic.IReadOnlyList[Windows.Devices.Radios.Radio]])
$radio = $radios | Where-Object { $_.Kind -eq 'Bluetooth' } | Select-Object -First 1
if (-not $radio) { throw 'No Bluetooth radio found' }
$target = switch ($env:DUODECK_MODE) {
  'on' { [Windows.Devices.Radios.RadioState]::On }
  'off' { [Windows.Devices.Radios.RadioState]::Off }
  default { if ($radio.State -eq 'On') { [Windows.Devices.Radios.RadioState]::Off } else { [Windows.Devices.Radios.RadioState]::On } }
}
Await ($radio.SetStateAsync($target)) ([Windows.Devices.Radios.RadioAccessStatus]) | Out-Null
"#;

async fn run(settings: &Value) -> Result<()> {
    let mode = parse_mode(settings, "toggle", &["toggle", "on", "off"])?;
    #[cfg(windows)]
    {
        use super::exec::powershell;
        use std::time::Duration;
        powershell(
            WIN_BT_SCRIPT,
            &[("DUODECK_MODE", mode)],
            Duration::from_secs(15),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        anyhow::bail!("Toggle Bluetooth is available on Windows only")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_invalid_mode() {
        assert!(run(&json!({"mode": "pair"})).await.is_err());
    }
}
