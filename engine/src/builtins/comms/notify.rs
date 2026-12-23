//! Shows a notification on the computer. The text reaches the fixed script as arguments, never inside it.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "notify",
    name: "Notify this computer",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

const SCRIPT: &str =
    "on run argv\n display notification (item 2 of argv) with title (item 1 of argv)\nend run";

fn form() -> Value {
    json!({"Settings":[
        {"key":"title","type":"text","label":"Title","default":"DuoDeck"},
        {"key":"message","type":"text","label":"Message","required":true}],"Icon":"bell"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let args = plan(settings)?;
        super::exec("/usr/bin/osascript", &args).await
    })
}

fn plan(settings: &Value) -> Result<Vec<String>> {
    let title = settings["title"]
        .as_str()
        .filter(|t| !t.is_empty())
        .unwrap_or("DuoDeck");
    let message = crate::computer::text(settings, "message")?;
    Ok(vec![
        "-e".into(),
        SCRIPT.into(),
        title.chars().take(100).collect(),
        message.chars().take(500).collect(),
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn text_is_an_argument_never_part_of_the_script() {
        let args = super::plan(&json!({"message": "\" & do shell script \"x"})).unwrap();
        assert_eq!(args[1], super::SCRIPT);
        assert_eq!(args[3], "\" & do shell script \"x");
        assert!(super::plan(&json!({})).is_err());
    }
}
