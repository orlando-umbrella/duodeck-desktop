//! `obs.connection`: OBS's own WebSocket server settings, read from OBS's config folder on this
//! computer, so a paired phone connects to OBS without anyone typing a port or password. Read only:
//! OBS's settings are never changed, and the password is never logged.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Enabled, port, password required, password.
type Settings = (Option<bool>, Option<u64>, Option<bool>, Option<String>);

/// OBS's config folder: `obs-studio` in the per-user application data folder.
fn obs_dir() -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home()?.join("Library/Application Support")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => home()?.join(".config"),
        }
    };
    Some(base.join("obs-studio"))
}

pub fn connection() -> Value {
    obs_dir().map_or(json!({"state":"missing"}), |dir| read(&dir))
}

/// `{"state":"missing"}` (OBS never ran here), `{"state":"off"}` (its WebSocket server is off) or
/// `{"state":"ready","port":4455,"password":"…"}` (`password` only when OBS asks for one).
pub fn read(dir: &Path) -> Value {
    if !dir.is_dir() {
        return json!({"state":"missing"});
    }
    // obs-websocket 5.1+ (OBS 30 on); 5.0 kept them in global.ini (user.ini from OBS 31).
    let settings = json_settings(dir).or_else(|| {
        ["user.ini", "global.ini"]
            .iter()
            .find_map(|f| ini(&std::fs::read_to_string(dir.join(f)).ok()?))
    });
    let Some((Some(true), port, auth, password)) = settings else {
        return json!({"state":"off"});
    };
    let port = port.filter(|p| (1..=65535).contains(p)).unwrap_or(4455);
    let mut out = json!({"state":"ready","port":port});
    if auth != Some(false)
        && let Some(p) = password.filter(|p| !p.is_empty())
    {
        out["password"] = json!(p);
    }
    out
}

fn json_settings(dir: &Path) -> Option<Settings> {
    let path = dir.join("plugin_config/obs-websocket/config.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some((
        v["server_enabled"].as_bool(),
        v["server_port"].as_u64(),
        v["auth_required"].as_bool(),
        v["server_password"].as_str().map(str::to_owned),
    ))
}

/// The `[OBSWebSocket]` section of an OBS ini file.
fn ini(text: &str) -> Option<Settings> {
    let mut section = false;
    let (mut enabled, mut port, mut auth, mut password) = (None, None, None, None);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[OBSWebSocket]";
        } else if section && let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            match k.trim() {
                "ServerEnabled" => enabled = Some(v == "true"),
                "ServerPort" => port = v.parse().ok(),
                "AuthRequired" => auth = Some(v == "true"),
                "ServerPassword" => password = Some(v.to_owned()),
                _ => {}
            }
        }
    }
    enabled.map(|e| (Some(e), port, auth, password))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("duodeck-obs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn missing_off_and_ready() {
        let d = dir("json");
        assert_eq!(read(&d)["state"], "missing");
        std::fs::create_dir_all(d.join("plugin_config/obs-websocket")).unwrap();
        assert_eq!(read(&d)["state"], "off");
        let cfg = d.join("plugin_config/obs-websocket/config.json");
        let write = |enabled: bool, port: u16, auth: bool| {
            let v = json!({"server_enabled":enabled,"server_port":port,"auth_required":auth,"server_password":"pw"});
            std::fs::write(&cfg, v.to_string()).unwrap();
        };
        write(false, 4455, true);
        assert_eq!(read(&d), json!({"state":"off"}));
        write(true, 4460, true);
        assert_eq!(
            read(&d),
            json!({"state":"ready","port":4460,"password":"pw"})
        );
        write(true, 4455, false);
        assert_eq!(read(&d), json!({"state":"ready","port":4455}));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn older_ini() {
        let d = dir("ini");
        std::fs::create_dir_all(&d).unwrap();
        let ini = "[General]\nServerEnabled=false\n[OBSWebSocket]\nServerEnabled=true\n\
                   ServerPort=4455\nAuthRequired=true\nServerPassword=secret\n";
        std::fs::write(d.join("global.ini"), ini).unwrap();
        assert_eq!(
            read(&d),
            json!({"state":"ready","port":4455,"password":"secret"})
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
