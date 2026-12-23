//! Plays an alert sound on the computer, to find it or call someone to it.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "ring",
    name: "Ring this computer",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

const SOUNDS: &[&str] = &["Glass", "Sosumi", "Submarine", "Hero"];

fn form() -> Value {
    json!({"Settings":[
        super::enum_setting("sound","Sound",&SOUNDS.iter().map(|s| (*s, *s)).collect::<Vec<_>>()),
        {"key":"times","type":"number","label":"Times","min":1,"max":10,"step":1,"default":3}],"Icon":"bell-ringing"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let (file, times) = plan(settings)?;
        for _ in 0..times {
            crate::computer::run("/usr/bin/afplay", &[&file]).await?;
        }
        Ok(())
    })
}

fn plan(settings: &Value) -> Result<(String, u64)> {
    let sound = super::choice(settings, "sound", SOUNDS)?;
    let times = settings["times"].as_u64().unwrap_or(3).clamp(1, 10);
    Ok((format!("/System/Library/Sounds/{sound}.aiff"), times))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn only_listed_sounds_and_a_bounded_count() {
        assert_eq!(
            super::plan(&json!({})).unwrap(),
            ("/System/Library/Sounds/Glass.aiff".to_owned(), 3)
        );
        assert_eq!(
            super::plan(&json!({"sound": "Hero", "times": 99}))
                .unwrap()
                .1,
            10
        );
        assert!(super::plan(&json!({"sound": "../../etc/passwd"})).is_err());
    }
}
