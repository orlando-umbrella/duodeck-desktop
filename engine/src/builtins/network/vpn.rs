//! Connect or disconnect a system VPN on macOS (`scutil --nc`) and Windows (`rasdial`).
use super::exec::{parse_mode, safe_arg};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "vpn",
    name: "VPN",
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
            {"key": "name", "type": "text", "label": "VPN name", "required": true},
            {
                "key": "mode",
                "type": "enum",
                "label": "Mode",
                "default": "toggle",
                "options": [
                    {"value": "toggle", "label": "Toggle"},
                    {"value": "connect", "label": "Connect"},
                    {"value": "disconnect", "label": "Disconnect"}
                ]
            }
        ],
        "Icon": "shield"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn scutil_is_connected(status_output: &str) -> bool {
    status_output
        .lines()
        .next()
        .is_some_and(|line| line.trim().eq_ignore_ascii_case("Connected"))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn rasdial_is_connected(rasdial_output: &str, name: &str) -> bool {
    rasdial_output
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(name))
}

async fn run(settings: &Value) -> Result<()> {
    let name = safe_arg(settings, "name", 128)?;
    let mode = parse_mode(settings, "toggle", &["toggle", "connect", "disconnect"])?;
    #[cfg(target_os = "macos")]
    {
        use super::exec::output;
        use std::time::Duration;
        let limit = Duration::from_secs(20);
        let action = match mode {
            "connect" => "start",
            "disconnect" => "stop",
            _ => {
                let status = output("/usr/sbin/scutil", &["--nc", "status", name], &[], limit)
                    .await
                    .unwrap_or_default();
                if scutil_is_connected(&status) {
                    "stop"
                } else {
                    "start"
                }
            }
        };
        output("/usr/sbin/scutil", &["--nc", action, name], &[], limit).await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use super::exec::output;
        use std::time::Duration;
        let limit = Duration::from_secs(20);
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let rasdial = format!(r"{root}\System32\rasdial.exe");
        let disconnect = match mode {
            "connect" => false,
            "disconnect" => true,
            _ => {
                let active = output(&rasdial, &[], &[], limit).await.unwrap_or_default();
                rasdial_is_connected(&active, name)
            }
        };
        if disconnect {
            output(&rasdial, &[name, "/DISCONNECT"], &[], limit).await?;
        } else {
            output(&rasdial, &[name], &[], limit).await?;
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (name, mode);
        anyhow::bail!("VPN control requires macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vpn_connection_status() {
        assert!(scutil_is_connected("Connected\n  Extended Status : 0"));
        assert!(!scutil_is_connected("Disconnected"));
        assert!(rasdial_is_connected(
            "Connected to\nWork VPN\nCommand completed successfully.",
            "Work VPN"
        ));
        assert!(!rasdial_is_connected("No connections", "Work VPN"));
    }

    #[tokio::test]
    async fn rejects_empty_name_or_bad_mode() {
        assert!(run(&json!({"name": ""})).await.is_err());
        assert!(
            run(&json!({"name": "Work", "mode": "bounce"}))
                .await
                .is_err()
        );
    }
}
