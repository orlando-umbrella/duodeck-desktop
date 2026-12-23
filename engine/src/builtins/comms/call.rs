//! Starts a call from the computer: FaceTime or the phone-call app. The system asks before it dials.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "call",
    name: "Call",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"number","type":"text","label":"Phone number or Apple ID","required":true},
        super::enum_setting("app","With",&[("phone","Phone"),("facetime","FaceTime video (Mac)"),("facetime-audio","FaceTime audio (Mac)")])],"Icon":"phone"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move { crate::computer::open_url(&link(settings, cfg!(windows))?).await })
}

fn link(settings: &Value, windows: bool) -> Result<String> {
    let who = crate::computer::text(settings, "number")?;
    // A phone number, or (with an @) an Apple ID: nothing else reaches the link.
    let apple_id = who.contains('@');
    let ok = |c: char| {
        if apple_id {
            c.is_ascii_alphanumeric() || "@.-_+".contains(c)
        } else {
            c.is_ascii_digit() || "+*#,;-.() ".contains(c)
        }
    };
    if !who.chars().all(ok) {
        anyhow::bail!("number has characters that are not allowed");
    }
    let who = who.replace(' ', "");
    match super::choice(settings, "app", &["phone", "facetime", "facetime-audio"])? {
        "phone" => Ok(format!("tel:{who}")),
        _ if windows => anyhow::bail!("FaceTime is a Mac app"),
        app => Ok(format!("{app}:{who}")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn links_are_one_scheme_and_one_checked_value() {
        assert_eq!(
            super::link(&json!({"number": "+1 555 1234"}), false).unwrap(),
            "tel:+15551234"
        );
        assert_eq!(
            super::link(&json!({"number": "a@b.co", "app": "facetime"}), false).unwrap(),
            "facetime:a@b.co"
        );
        assert!(super::link(&json!({"number": "1", "app": "facetime"}), true).is_err());
        assert!(super::link(&json!({"number": "1; open x"}), false).is_err());
    }
}
