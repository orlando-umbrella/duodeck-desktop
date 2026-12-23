//! Built-ins of this batch: one file each in `comms/`, and one line each here. These act on the computer itself (its repos,
//! containers, remote hosts); what runs wholly on the phone (calls, mail, push alerts, tiles) is a phone action. They run
//! programs from fixed paths with argument arrays, never a shell, and are Mac only except Open repo: a Microsoft Store build
//! may not run user commands.
use super::Builtin;
use anyhow::{Result, bail};
use serde_json::Value;
use std::path::Path;

mod call;
mod devserver;
mod directions;
mod docker;
mod git;
mod mail;
mod notify;
mod open_repo;
mod ring;
mod ssh;
mod tailscale;

pub const ACTIONS: &[Builtin] = &[
    open_repo::ACTION,
    git::ACTION,
    docker::ACTION,
    devserver::ACTION,
    ssh::ACTION,
    tailscale::ACTION,
    ring::ACTION,
    notify::ACTION,
    call::ACTION,
    mail::ACTION,
    directions::ACTION,
];

pub(crate) fn tailscale_cli() -> Result<String> {
    first_existing(&[
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ])
}

/// An existing absolute folder: a repo or a project root.
pub(crate) fn folder(settings: &Value, field: &str) -> Result<String> {
    let value = crate::computer::text(settings, field)?;
    if !Path::new(value).is_absolute() || !Path::new(value).is_dir() {
        bail!("{field} must be an existing folder (full path)");
    }
    Ok(value.to_owned())
}

/// A name that can never read as an option or carry a shell or path trick: host, branch, container.
pub(crate) fn name<'a>(settings: &'a Value, field: &str) -> Result<&'a str> {
    let value = crate::computer::text(settings, field)?;
    let ok = value.len() <= 128
        && !value.starts_with(['-', '.', '/'])
        && !value.contains("..")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '/' | ':'));
    if !ok {
        bail!("{field} has characters that are not allowed");
    }
    Ok(value)
}

/// One of the listed words; the first is the default when the key has none.
pub(crate) fn choice<'a>(settings: &'a Value, field: &str, allowed: &[&'a str]) -> Result<&'a str> {
    match settings[field].as_str() {
        None => Ok(allowed[0]),
        Some(v) => allowed
            .iter()
            .copied()
            .find(|a| *a == v)
            .ok_or_else(|| anyhow::anyhow!("{field} is not one of {allowed:?}")),
    }
}

/// The first of `candidates` that exists: a tool installed in more than one place.
pub(crate) fn first_existing(candidates: &[&str]) -> Result<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| (*p).to_owned())
        .ok_or_else(|| anyhow::anyhow!("{} is not installed", candidates[0]))
}

pub(crate) async fn exec(program: &str, args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::computer::run(program, &args).await
}

pub(crate) fn enum_setting(key: &str, label: &str, options: &[(&str, &str)]) -> Value {
    serde_json::json!({"key":key,"type":"enum","label":label,"default":options[0].0,
        "options":options.iter().map(|(v,l)| serde_json::json!({"value":v,"label":l})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn names_never_read_as_options_or_paths() {
        for bad in [
            "-oProxyCommand=x",
            "../x",
            "a b",
            "a;b",
            "$(x)",
            ".hidden",
            "/abs",
            "",
        ] {
            assert!(super::name(&json!({"n": bad}), "n").is_err(), "{bad}");
        }
        for good in ["feature/x-1", "web-1", "me@host.example", "10.0.0.1:22"] {
            assert!(super::name(&json!({"n": good}), "n").is_ok(), "{good}");
        }
    }

    #[test]
    fn a_choice_is_listed_or_the_default() {
        assert_eq!(super::choice(&json!({}), "c", &["a", "b"]).unwrap(), "a");
        assert_eq!(
            super::choice(&json!({"c": "b"}), "c", &["a", "b"]).unwrap(),
            "b"
        );
        assert!(super::choice(&json!({"c": "x"}), "c", &["a", "b"]).is_err());
    }

    #[test]
    fn folders_must_exist_and_be_absolute() {
        assert!(super::folder(&json!({"p": "relative"}), "p").is_err());
        assert!(super::folder(&json!({"p": "/definitely/not/here"}), "p").is_err());
        assert!(super::folder(&json!({"p": std::env::temp_dir().to_str().unwrap()}), "p").is_ok());
    }
}
