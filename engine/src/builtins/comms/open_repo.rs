//! Opens a project folder in VS Code, Xcode or Terminal.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "open-repo",
    name: "Open repo",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"path","type":"text","label":"Folder","required":true},
        super::enum_setting("app","Open in",&[("vscode","VS Code"),("xcode","Xcode (Mac)"),("terminal","Terminal (Mac)")])],"Icon":"code"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move {
        let path = super::folder(settings, "path")?;
        let app = super::choice(settings, "app", &["vscode", "xcode", "terminal"])?;
        if cfg!(windows) {
            if app != "vscode" {
                bail!("Windows opens VS Code only");
            }
            return crate::computer::open_url(&vscode_url(&path)).await;
        }
        let name = match app {
            "vscode" => "Visual Studio Code",
            "xcode" => "Xcode",
            _ => "Terminal",
        };
        crate::computer::run("/usr/bin/open", &["-a", name, "--", &path]).await
    })
}

/// `vscode://file/<path>`, the path percent-encoded with forward slashes.
fn vscode_url(path: &str) -> String {
    let mut url = String::from("vscode://file/");
    for b in path.replace('\\', "/").bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            url.push(b as char);
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_vscode_link_encodes_the_path() {
        assert_eq!(
            super::vscode_url(r"C:\Users\me\my repo#1"),
            "vscode://file/C:/Users/me/my%20repo%231"
        );
    }
}
