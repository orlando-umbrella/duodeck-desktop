//! Live tile for Windows Bluetooth peripheral battery via PnP `DEVPKEY_Bluetooth_Battery`.
//! Mac already ships the first-party `com.duodeck.btbattery` plugin.
use crate::builtins::{Builtin, KEY};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "bt-battery",
    name: "Bluetooth battery",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "bluetooth", "Live": "level"})
}

fn press(_settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async { Ok(()) })
}
