//! Opens the default mail app with a message ready to send.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "mail",
    name: "Email",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"to","type":"text","label":"To","required":true},
        {"key":"subject","type":"text","label":"Subject"},
        {"key":"body","type":"text","label":"Message"}],"Icon":"envelope"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move { crate::computer::open_url(&link(settings)?).await })
}

pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn link(settings: &Value) -> Result<String> {
    let to = crate::computer::text(settings, "to")?;
    if to.contains(['\n', '\r']) {
        anyhow::bail!("to must be one line");
    }
    let field = |k: &str| encode(settings[k].as_str().unwrap_or(""));
    Ok(format!(
        "mailto:{}?subject={}&body={}",
        encode(to).replace("%40", "@"),
        field("subject"),
        field("body")
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_message_is_percent_encoded_and_the_address_one_line() {
        let s = json!({"to": "a@b.co", "subject": "S & T", "body": "Hi\nthere"});
        assert_eq!(
            super::link(&s).unwrap(),
            "mailto:a@b.co?subject=S%20%26%20T&body=Hi%0Athere"
        );
        assert!(super::link(&json!({"to": "a@b.co\nBcc: x"})).is_err());
    }
}
