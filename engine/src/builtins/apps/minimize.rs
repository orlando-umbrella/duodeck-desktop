//! Minimizes the active window; on a Mac it can hide the whole app instead.
use super::util::{CMD, WIN, choice, tap};
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "minimize-window",
    name: "Hide or minimize",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"mode","type":"enum","label":"Do","default":"minimize","options":[{"value":"minimize","label":"Minimize window"},{"value":"hide","label":"Hide app"}]}],"Icon":"eye-slash"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let hide = choice(settings, "mode", "minimize", &["minimize", "hide"])? == "hide";
    if cfg!(windows) {
        // Win+Down restores a maximized window first and minimizes it the second time.
        tap("down", WIN)?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        return tap("down", WIN);
    }
    tap(if hide { "h" } else { "m" }, CMD)
}
