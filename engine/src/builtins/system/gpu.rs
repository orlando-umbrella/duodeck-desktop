//! Live tile for Windows GPU utilization (%) via PDH GPU Engine counters.
//! Mac GPU telemetry requires private `IOHIDEventSystem`/`IOReport` and is skipped.
use crate::builtins::{Builtin, KEY};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

const WINDOWS: &[&str] = &["windows"];

pub const ACTION: Builtin = Builtin {
    id: "gpu",
    name: "GPU",
    os: WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings": [], "Icon": "cpu", "Live": "level"})
}

fn press(_settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async { Ok(()) })
}
