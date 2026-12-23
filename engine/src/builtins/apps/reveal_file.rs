//! Shows a file or folder in Finder or Explorer.
use super::util::path;
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "reveal-file",
    name: "Reveal in Finder or Explorer",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"path","type":"text","label":"File or folder","required":true}],"Icon":"folder"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let path = path(settings, "path")?;
    reveal(&path).await
}

#[cfg(windows)]
async fn reveal(path: &str) -> Result<()> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    super::util::launch(
        &format!(r"{root}\explorer.exe"),
        &[&format!("/select,{path}")],
    )
    .await
}
#[cfg(not(windows))]
async fn reveal(path: &str) -> Result<()> {
    crate::computer::run("/usr/bin/open", &["-R", "--", path]).await
}
