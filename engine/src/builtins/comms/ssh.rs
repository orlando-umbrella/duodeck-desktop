//! Runs one command on a remote host with the system ssh, using the person's own keys and ~/.ssh/config. Key based only
//! (BatchMode): it never waits for a password. Anything a press runs remotely is a person's own command, so it asks first.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "ssh",
    name: "SSH command",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"host","type":"text","label":"Host (name from ~/.ssh/config, or user@host)","required":true},
        {"key":"command","type":"text","label":"Command","required":true}],"Icon":"terminal-window"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move { super::exec("/usr/bin/ssh", &plan(settings)?).await })
}

fn plan(settings: &Value) -> Result<Vec<String>> {
    let host = super::name(settings, "host")?;
    let command = crate::computer::text(settings, "command")?;
    Ok([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "--",
        host,
        command,
    ]
    .map(String::from)
    .to_vec())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_host_cannot_be_an_option_and_the_command_is_one_argument() {
        let args = super::plan(&json!({"host": "web", "command": "uptime; ls"})).unwrap();
        assert_eq!(args[4..], ["--", "web", "uptime; ls"]);
        assert!(args.contains(&"BatchMode=yes".to_owned()));
        assert!(super::plan(&json!({"host": "-oProxyCommand=x", "command": "ls"})).is_err());
        assert!(super::plan(&json!({"host": "web"})).is_err());
        assert!(super::ACTION.sensitive);
    }
}
