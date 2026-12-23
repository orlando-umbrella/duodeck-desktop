//! Brings an app to the front (starts it when it is not running).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "focus-app",
    name: "Focus app",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"bundleId","type":"app","label":"App","required":true}],"Icon":"app-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    // Open app starts the app, or brings it to the front when it already runs.
    crate::computer::execute("com.duodeck.computer.open-app", settings).await
}
