//! Pulls, fetches or switches branch in a repo folder.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "git",
    name: "Git",
    os: MAC,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"path","type":"text","label":"Repo folder","required":true},
        super::enum_setting("command","Command",&[("pull","Pull"),("fetch","Fetch"),("switch","Switch branch")]),
        {"key":"branch","type":"text","label":"Branch (for Switch)"}],"Icon":"git-branch"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let args = plan(settings)?;
        super::exec(
            &super::first_existing(&["/usr/bin/git", "/opt/homebrew/bin/git"])?,
            &args,
        )
        .await
    })
}

fn plan(settings: &Value) -> Result<Vec<String>> {
    let mut args = vec!["-C".to_owned(), super::folder(settings, "path")?];
    match super::choice(settings, "command", &["pull", "fetch", "switch"])? {
        "pull" => args.extend(["pull".into(), "--ff-only".into()]),
        "fetch" => args.push("fetch".into()),
        _ => args.extend([
            "switch".into(),
            "--".into(),
            super::name(settings, "branch")?.to_owned(),
        ]),
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    fn tmp() -> String {
        std::env::temp_dir().to_str().unwrap().to_owned()
    }

    #[test]
    fn pull_never_merges_and_switch_cannot_take_an_option() {
        let args = super::plan(&json!({"path": tmp()})).unwrap();
        assert_eq!(args[2..], ["pull", "--ff-only"]);
        let args = super::plan(&json!({"path": tmp(), "command": "switch", "branch": "feature/x"}))
            .unwrap();
        assert_eq!(args[2..], ["switch", "--", "feature/x"]);
        assert!(
            super::plan(&json!({"path": tmp(), "command": "switch", "branch": "--detach"}))
                .is_err()
        );
        assert!(super::plan(&json!({"path": tmp(), "command": "push"})).is_err());
    }
}
