//! Turns Tailscale on or off, or sets or clears the exit node, through the app's own command line tool.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "tailscale",
    name: "Tailscale",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        super::enum_setting("command","Command",&[("up","Connect"),("down","Disconnect"),("exit-on","Use exit node"),("exit-off","Stop using exit node")]),
        {"key":"node","type":"text","label":"Exit node (name or IP, for Use exit node)"}],"Icon":"wifi-high"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let args = plan(settings)?;
        let cli = super::first_existing(&[
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ])?;
        super::exec(&cli, &args).await
    })
}

fn plan(settings: &Value) -> Result<Vec<String>> {
    Ok(
        match super::choice(settings, "command", &["up", "down", "exit-on", "exit-off"])? {
            "up" => vec!["up".into()],
            "down" => vec!["down".into()],
            "exit-on" => vec![
                "set".into(),
                format!("--exit-node={}", super::name(settings, "node")?),
            ],
            _ => vec!["set".into(), "--exit-node=".into()],
        },
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_exit_node_is_one_checked_value() {
        assert_eq!(
            super::plan(&json!({"command": "exit-on", "node": "100.64.0.1"})).unwrap(),
            ["set", "--exit-node=100.64.0.1"]
        );
        assert_eq!(
            super::plan(&json!({"command": "exit-off"})).unwrap(),
            ["set", "--exit-node="]
        );
        assert!(
            super::plan(&json!({"command": "exit-on", "node": "x --advertise-exit-node"})).is_err()
        );
        assert!(super::plan(&json!({"command": "exit-on"})).is_err());
    }
}
