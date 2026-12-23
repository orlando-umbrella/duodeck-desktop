//! Toggle or set Wi-Fi power on macOS (`networksetup`) and Windows (WinRT `Radio`).
use super::exec::parse_mode;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "wifi-toggle",
    name: "Toggle Wi-Fi",
    os: MAC_WINDOWS,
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
        "Icon": "wifi-high"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

/// Finds the BSD device name (typically `en0`) for the Wi-Fi hardware port in `networksetup -listallhardwareports`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn parse_wifi_device(ports_output: &str) -> String {
    let mut next_is_wifi = false;
    for line in ports_output.lines() {
        let trimmed = line.trim();
        if let Some(port) = trimmed.strip_prefix("Hardware Port:") {
            let name = port.trim();
            next_is_wifi =
                name.eq_ignore_ascii_case("Wi-Fi") || name.eq_ignore_ascii_case("AirPort");
        } else if next_is_wifi && let Some(dev) = trimmed.strip_prefix("Device:") {
            let dev = dev.trim();
            if !dev.is_empty() {
                return dev.to_owned();
            }
        }
    }
    "en0".to_owned()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_airport_power_is_on(output: &str) -> bool {
    output
        .trim()
        .rsplit_once(':')
        .map(|(_, v)| v.trim().eq_ignore_ascii_case("on"))
        .unwrap_or(false)
}

#[cfg(windows)]
const WIN_WIFI_SCRIPT: &str = r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, $type) { $t = $asTaskGeneric.MakeGenericMethod($type).Invoke($null, @($op)); $t.Wait() | Out-Null; $t.Result }
[Windows.Devices.Radios.Radio,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
[Windows.Devices.Radios.RadioAccessStatus,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
[Windows.Devices.Radios.RadioState,Windows.System.Devices,ContentType=WindowsRuntime] | Out-Null
$access = Await ([Windows.Devices.Radios.Radio]::RequestAccessAsync()) ([Windows.Devices.Radios.RadioAccessStatus])
if ($access -ne 'Allowed') { throw "Radio access denied: $access" }
$radios = Await ([Windows.Devices.Radios.Radio]::GetRadiosAsync()) ([System.Collections.Generic.IReadOnlyList[Windows.Devices.Radios.Radio]])
$radio = $radios | Where-Object { $_.Kind -eq 'WiFi' } | Select-Object -First 1
if (-not $radio) { throw 'No Wi-Fi radio found' }
$target = switch ($env:DUODECK_MODE) {
  'on' { [Windows.Devices.Radios.RadioState]::On }
  'off' { [Windows.Devices.Radios.RadioState]::Off }
  default { if ($radio.State -eq 'On') { [Windows.Devices.Radios.RadioState]::Off } else { [Windows.Devices.Radios.RadioState]::On } }
}
Await ($radio.SetStateAsync($target)) ([Windows.Devices.Radios.RadioAccessStatus]) | Out-Null
"#;

async fn run(settings: &Value) -> Result<()> {
    let mode = parse_mode(settings, "toggle", &["toggle", "on", "off"])?;
    #[cfg(target_os = "macos")]
    {
        use super::exec::output;
        use std::time::Duration;
        let limit = Duration::from_secs(10);
        let ports = output(
            "/usr/sbin/networksetup",
            &["-listallhardwareports"],
            &[],
            limit,
        )
        .await
        .unwrap_or_default();
        let dev = parse_wifi_device(&ports);
        let target = match mode {
            "on" => "on",
            "off" => "off",
            _ => {
                let state = output(
                    "/usr/sbin/networksetup",
                    &["-getairportpower", &dev],
                    &[],
                    limit,
                )
                .await?;
                if parse_airport_power_is_on(&state) {
                    "off"
                } else {
                    "on"
                }
            }
        };
        output(
            "/usr/sbin/networksetup",
            &["-setairportpower", &dev, target],
            &[],
            limit,
        )
        .await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use super::exec::powershell;
        use std::time::Duration;
        powershell(
            WIN_WIFI_SCRIPT,
            &[("DUODECK_MODE", mode)],
            Duration::from_secs(15),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = mode;
        anyhow::bail!("Toggle Wi-Fi requires macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wifi_hardware_port_and_power() {
        let sample = "\
Hardware Port: Ethernet
Device: en1
Ethernet Address: 00:11:22:33:44:55

Hardware Port: Wi-Fi
Device: en0
Ethernet Address: aa:bb:cc:dd:ee:ff
";
        assert_eq!(parse_wifi_device(sample), "en0");
        assert_eq!(
            parse_wifi_device("Hardware Port: Ethernet\nDevice: en1"),
            "en0"
        );
        assert!(parse_airport_power_is_on("Wi-Fi Power (en0): On"));
        assert!(!parse_airport_power_is_on("Wi-Fi Power (en0): Off"));
    }

    #[tokio::test]
    async fn rejects_invalid_mode() {
        assert!(run(&json!({"mode": "airplane"})).await.is_err());
    }
}
