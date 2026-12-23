//! Puts the computer to sleep (or hibernates on Windows). Marked sensitive so phones confirm first.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "sleep",
    name: "Sleep computer",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Sleep,
    Hibernate,
}

impl Mode {
    pub fn parse(settings: &Value) -> Result<Self> {
        match settings.get("mode") {
            None | Some(Value::Null) => Ok(Self::Sleep),
            Some(Value::String(s)) => match s.as_str() {
                "sleep" => Ok(Self::Sleep),
                "hibernate" => Ok(Self::Hibernate),
                other => bail!("sleep mode must be sleep or hibernate, not {other:?}"),
            },
            Some(_) => bail!("sleep mode must be sleep or hibernate"),
        }
    }
}

fn form() -> Value {
    let options = if cfg!(windows) {
        json!([
            {"value": "sleep", "label": "Sleep"},
            {"value": "hibernate", "label": "Hibernate"}
        ])
    } else {
        json!([{"value": "sleep", "label": "Sleep"}])
    };
    json!({
        "Settings": [{
            "key": "mode",
            "type": "enum",
            "label": "Mode",
            "default": "sleep",
            "options": options
        }],
        "Icon": "moon-stars"
    })
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let mode = Mode::parse(settings)?;
    #[cfg(target_os = "macos")]
    {
        if mode == Mode::Hibernate {
            bail!("hibernate is only supported on Windows");
        }
        crate::computer::run("/usr/bin/pmset", &["sleepnow"]).await
    }
    #[cfg(windows)]
    {
        let hibernate = i32::from(mode == Mode::Hibernate);
        tokio::task::spawn_blocking(move || win_suspend(hibernate)).await?
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = mode;
        bail!("sleep requires macOS or Windows")
    }
}

#[cfg(windows)]
fn win_suspend(hibernate: i32) -> Result<()> {
    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn SetSuspendState(hibernate: i32, force: i32, wakeup_events_disabled: i32) -> i32;
    }
    if unsafe { SetSuspendState(hibernate, 0, 0) } == 0 {
        bail!("Windows refused to suspend");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sleep_modes_and_rejects_invalid() {
        assert_eq!(Mode::parse(&json!({})).unwrap(), Mode::Sleep);
        assert_eq!(Mode::parse(&json!({"mode": "sleep"})).unwrap(), Mode::Sleep);
        assert_eq!(
            Mode::parse(&json!({"mode": "hibernate"})).unwrap(),
            Mode::Hibernate
        );
        for bad in [json!({"mode": "shutdown"}), json!({"mode": 1})] {
            assert!(Mode::parse(&bad).is_err(), "{bad}");
        }
        const { assert!(ACTION.sensitive) };
    }
}
