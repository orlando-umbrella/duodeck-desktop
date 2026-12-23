//! Runs `npm run`, `make` or `cargo` with one task name in a project folder. Local only and a phone asks first.
use super::util::{choice, path};
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::Result;
use anyhow::bail;
use serde_json::{Value, json};
use std::time::Duration;
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "project-task",
    name: "Run project task",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"folder","type":"text","label":"Project folder","required":true},{"key":"tool","type":"enum","label":"Tool","default":"npm","options":[{"value":"npm","label":"npm run"},{"value":"make","label":"make"},{"value":"cargo","label":"cargo"}]},{"key":"task","type":"text","label":"Task","required":true}],"Icon":"hammer"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let folder = path(settings, "folder")?;
    let tool = choice(settings, "tool", "npm", &["npm", "make", "cargo"])?;
    let task = crate::computer::text(settings, "task")?;
    if !valid_task(task) {
        bail!("task is a name such as build, test or dev:server");
    }
    let dir = std::path::Path::new(&folder);
    if !dir.is_dir() {
        bail!("project folder not found");
    }
    // A login shell so npm and cargo are on PATH as in Terminal; the task is a positional argument, never part of the script.
    let script = match tool {
        "npm" => "npm run \"$1\"",
        "make" => "make \"$1\"",
        _ => "cargo \"$1\"",
    };
    super::util::output(
        "/bin/zsh",
        &["-l", "-c", script, "task", task],
        Some(dir),
        Duration::from_secs(600),
    )
    .await?;
    Ok(())
}

/// A task name: letters, digits and `: _ . -`, not starting with a dash (it would be a flag).
fn valid_task(task: &str) -> bool {
    !task.is_empty()
        && task.len() <= 100
        && !task.starts_with('-')
        && task
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_a_plain_name() {
        for good in ["build", "test:unit", "dev_server", "all-targets", "v1.2"] {
            assert!(valid_task(good), "{good}");
        }
        for bad in ["", "-rf", "a b", "a;b", "$(x)", "a/b"] {
            assert!(!valid_task(bad), "{bad}");
        }
    }
}
