//! Shows every window: Mission Control on a Mac, Task View on Windows.
use super::util::{WIN, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "mission-control",
    name: "Mission Control or Task View",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Icon":"app-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(_settings: &Value) -> Result<()> {
    if cfg!(windows) {
        return tap("tab", WIN);
    }
    crate::computer::run("/usr/bin/open", &["-a", "Mission Control"]).await
}
