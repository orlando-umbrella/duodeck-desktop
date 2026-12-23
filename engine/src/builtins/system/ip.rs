//! Live tile showing this computer's local IP address (and optional public IP); a press copies it to the clipboard.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{future::Future, net::UdpSocket, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "ip",
    name: "IP address",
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
            "key": "scope",
            "type": "enum",
            "label": "Show",
            "default": "local",
            "options": [
                {"value": "local", "label": "Local IP"},
                {"value": "public", "label": "Public IP"}
            ]
        }],
        "Icon": "globe",
        "Live": "text"
    })
}

/// Primary outbound local IPv4 address using a non-transmitting UDP route lookup.
pub fn local_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let want_public = settings.get("scope").and_then(Value::as_str) == Some("public");
    let ip = if want_public {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(4))
            .build()?;
        let body = client
            .get("https://api.ipify.org")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let trimmed = body.trim().to_owned();
        if trimmed.is_empty() {
            anyhow::bail!("public IP service returned empty response");
        }
        trimmed
    } else {
        local_ip().context("no local network address found")?
    };
    crate::computer::copy_text(&ip).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_ip_returns_valid_ip_when_routable() {
        if let Some(ip) = local_ip() {
            assert!(ip.parse::<std::net::IpAddr>().is_ok(), "{ip}");
        }
    }
}
