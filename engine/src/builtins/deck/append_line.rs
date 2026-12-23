//! Quick note: appends a timestamped line to a Markdown or text file on this computer (a daily note, a stream log).
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf, pin::Pin, time::SystemTime};

pub const ACTION: Builtin = Builtin {
    id: "append-line",
    name: "Quick note",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"path","type":"text","label":"File (.md or .txt)","required":true},
        {"key":"text","type":"text","label":"Line"}
    ],"Icon":"note-pencil"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let path = note_path(crate::computer::text(settings, "path")?)?;
    let text = settings["text"]
        .as_str()
        .unwrap_or("")
        .replace(['\r', '\n'], " ");
    let line = format!("- {} {}", utc_stamp(SystemTime::now()), text.trim())
        .trim_end()
        .to_owned()
        + "\n";
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .with_context(|| format!("cannot open {}", path.display()))?;
    tokio::io::AsyncWriteExt::write_all(&mut file, line.as_bytes()).await?;
    // tokio hands the write to a background thread: without a flush it can still be pending when the file drops.
    tokio::io::AsyncWriteExt::flush(&mut file).await?;
    Ok(())
}

/// Only a .md or .txt file, `~` for the home folder: a key can add notes, never write into a program or a setting.
fn note_path(raw: &str) -> Result<PathBuf> {
    let path = match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        Some(rest) => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .context("no home folder")?;
            PathBuf::from(home).join(rest)
        }
        None => PathBuf::from(raw),
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !path.is_absolute() || !matches!(ext.as_str(), "md" | "txt") {
        bail!("path must be a full path to a .md or .txt file");
    }
    Ok(path)
}

/// `2026-12-22 14:03Z`. shortcut: UTC, not local time (no time-zone crate here); switch when one is added.
fn utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stamps_utc_dates() {
        assert_eq!(utc_stamp(SystemTime::UNIX_EPOCH), "1970-01-01 00:00Z");
        // 2024-02-29 12:34 UTC
        assert_eq!(
            utc_stamp(SystemTime::UNIX_EPOCH + Duration::from_secs(1_709_210_040)),
            "2024-02-29 12:34Z"
        );
    }

    #[test]
    fn only_full_paths_to_notes() {
        for bad in ["notes.md", "/etc/hosts", "/tmp/run.sh", "~/x.app", ""] {
            assert!(note_path(bad).is_err(), "{bad}");
        }
        assert!(
            note_path(if cfg!(windows) {
                "C:\\n\\log.md"
            } else {
                "/tmp/log.md"
            })
            .is_ok()
        );
    }

    #[tokio::test]
    async fn appends_one_line_per_press() {
        let path = std::env::temp_dir().join(format!("duodeck-note-{}.md", uuid::Uuid::new_v4()));
        let settings = json!({"path": path.to_str().unwrap(), "text": "idea\nsplit"});
        run(&settings).await.unwrap();
        run(&settings).await.unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).ok();
        let lines: Vec<_> = written.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("- ") && lines[0].ends_with("Z idea split"),
            "{written}"
        );
    }
}
