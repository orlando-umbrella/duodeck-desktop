//! Toggles Screen Zoom (Opt+Cmd+8) on macOS or Windows Magnifier (Win+= / Win+Esc) on Windows.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "magnifier",
    name: "Screen magnifier",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: true,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Toggle,
    Off,
}

impl Mode {
    pub fn parse(settings: &Value) -> Result<Self> {
        match settings.get("mode") {
            None | Some(Value::Null) => Ok(Self::Toggle),
            Some(Value::String(s)) => match s.as_str() {
                "toggle" => Ok(Self::Toggle),
                "off" => Ok(Self::Off),
                other => bail!("magnifier mode must be toggle or off, not {other:?}"),
            },
            Some(_) => bail!("magnifier mode must be toggle or off"),
        }
    }
}

fn form() -> Value {
    let options = if cfg!(windows) {
        json!([
            {"value": "toggle", "label": "Open / Zoom in"},
            {"value": "off", "label": "Close Magnifier"}
        ])
    } else {
        json!([{"value": "toggle", "label": "Toggle zoom"}])
    };
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Mode",
            "default": "toggle",
            "options": options
        }],
        "Icon": "magnifying-glass-plus"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let mode = Mode::parse(settings)?;
    if cfg!(windows) {
        match mode {
            Mode::Toggle => crate::computer::send_key(24, 1 << 40), // Win + =
            Mode::Off => crate::computer::send_key(53, 1 << 40),    // Win + Esc
        }
    } else {
        // Opt + Cmd + 8
        crate::computer::send_key(28, (1 << 20) | (1 << 19))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_magnifier_modes() {
        assert_eq!(Mode::parse(&json!({})).unwrap(), Mode::Toggle);
        assert_eq!(Mode::parse(&json!({"mode": "off"})).unwrap(), Mode::Off);
        assert!(Mode::parse(&json!({"mode": "invalid"})).is_err());
    }
}
