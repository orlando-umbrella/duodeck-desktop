//! Starts a dev server (a program and its arguments, in a project folder) and stops it on the next press. It keeps only
//! the servers it started itself. The program is a full path: a menu-bar app has no shell PATH, and nothing goes through a shell.
use crate::builtins::{Builtin, KEY, MAC};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap, future::Future, path::Path, pin::Pin, process::Stdio, sync::Mutex,
};
use tokio::process::{Child, Command};

pub const ACTION: Builtin = Builtin {
    id: "dev-server",
    name: "Dev server",
    os: MAC,
    controllers: KEY,
    sensitive: true,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

/// Servers this engine started, by their key's program, arguments and folder. shortcut: a restart of the engine forgets
/// them (they keep running), when that matters keep a pid file.
static RUNNING: Mutex<Option<HashMap<String, Child>>> = Mutex::new(None);

fn form() -> Value {
    json!({"Settings":[
        {"key":"folder","type":"text","label":"Project folder","required":true},
        {"key":"program","type":"text","label":"Program (full path, e.g. /opt/homebrew/bin/npm)","required":true},
        {"key":"args","type":"text","label":"Arguments (e.g. run dev)"}],"Icon":"terminal"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move { toggle(settings) })
}

struct Plan {
    id: String,
    folder: String,
    program: String,
    args: Vec<String>,
}

fn plan(settings: &Value) -> Result<Plan> {
    let folder = super::folder(settings, "folder")?;
    let program = crate::computer::text(settings, "program")?;
    if !Path::new(program).is_absolute() || !Path::new(program).is_file() {
        bail!("program must be the full path of an installed program");
    }
    let args: Vec<String> = settings["args"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .map(String::from)
        .collect();
    Ok(Plan {
        id: format!("{folder}\0{program}\0{}", args.join("\0")),
        folder,
        program: program.to_owned(),
        args,
    })
}

fn toggle(settings: &Value) -> Result<()> {
    let plan = plan(settings)?;
    let mut guard = RUNNING.lock().unwrap();
    let running = guard.get_or_insert_with(HashMap::new);
    if let Some(mut child) = running.remove(&plan.id) {
        if child.try_wait()?.is_none() {
            return Ok(child.start_kill()?); // pressed again: stop it
        }
    }
    let child = Command::new(&plan.program)
        .args(&plan.args)
        .current_dir(&plan.folder)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start {}", plan.program))?;
    running.insert(plan.id, child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[tokio::test]
    async fn starts_then_stops_and_rejects_a_program_by_name() {
        let tmp = std::env::temp_dir().to_str().unwrap().to_owned();
        let sleep = if cfg!(windows) {
            "C:\\Windows\\System32\\timeout.exe"
        } else {
            "/bin/sleep"
        };
        let s = json!({"folder": tmp, "program": sleep, "args": "30"});
        if std::path::Path::new(sleep).is_file() {
            super::toggle(&s).unwrap();
            let id = super::plan(&s).unwrap().id;
            assert!(
                super::RUNNING
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .contains_key(&id)
            );
            super::toggle(&s).unwrap();
            assert!(
                !super::RUNNING
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .contains_key(&id)
            );
        }
        assert!(super::plan(&json!({"folder": tmp, "program": "npm"})).is_err());
    }
}
