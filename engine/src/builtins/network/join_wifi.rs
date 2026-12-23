//! Join a specific Wi-Fi network on macOS (`networksetup`) and Windows (`netsh wlan connect`).
use super::exec::safe_arg;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "join-wifi",
    name: "Join Wi-Fi",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({
        "Settings": [
            {"key": "ssid", "type": "text", "label": "Network name (SSID)", "required": true},
            {"key": "password", "type": "text", "label": "Password (optional)"}
        ],
        "Icon": "wifi-high"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let ssid = safe_arg(settings, "ssid", 64)?;
    let password = settings
        .get("password")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty() && !p.contains('\0'));
    #[cfg(target_os = "macos")]
    {
        use super::{exec::output, wifi::parse_wifi_device};
        use std::time::Duration;
        let limit = Duration::from_secs(20);
        let ports = output(
            "/usr/sbin/networksetup",
            &["-listallhardwareports"],
            &[],
            limit,
        )
        .await
        .unwrap_or_default();
        let dev = parse_wifi_device(&ports);
        let mut args = vec!["-setairportnetwork", dev.as_str(), ssid];
        if let Some(pw) = password {
            args.push(pw);
        }
        output("/usr/sbin/networksetup", &args, &[], limit).await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use super::exec::output;
        use std::time::Duration;
        let _ = password;
        // Connects to an existing saved Windows WLAN profile by name.
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let netsh = format!(r"{root}\System32\netsh.exe");
        let name_arg = format!("name={ssid}");
        output(
            &netsh,
            &["wlan", "connect", &name_arg],
            &[],
            Duration::from_secs(15),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (ssid, password);
        anyhow::bail!("Join Wi-Fi requires macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_empty_or_flag_ssid() {
        for bad in ["", "   ", "-v", "bad\nssid"] {
            assert!(run(&json!({"ssid": bad})).await.is_err(), "{bad:?}");
        }
    }
}
