//! Connect or disconnect a paired Bluetooth device (such as AirPods) on macOS via public `IOBluetooth`.
use super::exec::{parse_mode, safe_arg};
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "bluetooth-device",
    name: "Bluetooth device",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({
        "Settings": [
            {"key": "device", "type": "text", "label": "Device name or address", "required": true},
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
        "Icon": "bluetooth-connected"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

#[cfg(target_os = "macos")]
const MAC_BT_SCRIPT: &str = r#"
ObjC.import('IOBluetooth');
function run(argv) {
  const query = (argv[0] || '').toLowerCase();
  const mode = argv[1] || 'toggle';
  const devices = $.IOBluetoothDevice.pairedDevices;
  const count = devices ? devices.count : 0;
  for (let i = 0; i < count; i++) {
    const dev = devices.objectAtIndex(i);
    const name = ObjC.unwrap(dev.name || '') .toLowerCase();
    const addr = ObjC.unwrap(dev.addressString || '').toLowerCase();
    if (name === query || addr === query) {
      const connected = dev.isConnected;
      const shouldConnect = mode === 'connect' || (mode === 'toggle' && !connected);
      const rc = shouldConnect ? dev.openConnection : dev.closeConnection;
      if (rc !== 0) { throw new Error('Bluetooth action failed: ' + rc); }
      return shouldConnect ? 'connected' : 'disconnected';
    }
  }
  throw new Error('Paired Bluetooth device not found');
}
"#;

async fn run(settings: &Value) -> Result<()> {
    let device = safe_arg(settings, "device", 128)?;
    let mode = parse_mode(settings, "toggle", &["toggle", "connect", "disconnect"])?;
    #[cfg(target_os = "macos")]
    {
        use super::exec::osascript;
        use std::time::Duration;
        osascript(
            "JavaScript",
            MAC_BT_SCRIPT,
            &[device, mode],
            Duration::from_secs(20),
        )
        .await?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (device, mode);
        anyhow::bail!("Bluetooth device control requires macOS")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_empty_device_or_bad_mode() {
        assert!(run(&json!({"device": ""})).await.is_err());
        assert!(
            run(&json!({"device": "AirPods", "mode": "reset"}))
                .await
                .is_err()
        );
    }
}
