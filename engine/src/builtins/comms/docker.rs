//! Starts, stops or restarts a container by name. The Docker socket is root-equivalent, so a press asks first.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "docker",
    name: "Docker container",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"container","type":"text","label":"Container name","required":true},
        super::enum_setting("command","Command",&[("start","Start"),("stop","Stop"),("restart","Restart")])],"Icon":"cube"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let args = plan(settings)?;
        let docker = super::first_existing(&[
            "/usr/local/bin/docker",
            "/opt/homebrew/bin/docker",
            "/Applications/Docker.app/Contents/Resources/bin/docker",
        ])?;
        super::exec(&docker, &args).await
    })
}

fn plan(settings: &Value) -> Result<Vec<String>> {
    let command = super::choice(settings, "command", &["start", "stop", "restart"])?;
    Ok(vec![
        command.into(),
        super::name(settings, "container")?.to_owned(),
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_container_is_one_name_and_the_command_is_listed() {
        assert_eq!(
            super::plan(&json!({"container": "web-1"})).unwrap(),
            ["start", "web-1"]
        );
        assert_eq!(
            super::plan(&json!({"container": "db", "command": "stop"})).unwrap(),
            ["stop", "db"]
        );
        assert!(super::plan(&json!({"container": "-a"})).is_err());
        assert!(super::plan(&json!({"container": "db", "command": "rm"})).is_err());
        assert!(super::ACTION.sensitive);
    }
}
