//! Speaks a line through the computer's speakers: `say` on macOS, the .NET speech synthesizer on Windows.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "speak",
    name: "Speak text",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"text","type":"text","label":"Say","required":true}],"Icon":"speaker-high"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

const MAX_CHARS: usize = 1000;

fn line(settings: &Value) -> Result<&str> {
    let text = crate::computer::text(settings, "text")?;
    if text.chars().count() > MAX_CHARS {
        bail!("text must be at most {MAX_CHARS} characters");
    }
    Ok(text)
}

async fn run(settings: &Value) -> Result<()> {
    let text = line(settings)?;
    let limit = std::time::Duration::from_secs(300);
    #[cfg(target_os = "macos")]
    {
        // `--` so a line that starts with a dash is words, not an option.
        super::exec::output("/usr/bin/say", &["--", text], &[], limit).await?;
        Ok(())
    }
    #[cfg(windows)]
    {
        const SCRIPT: &str = "Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak($env:DUODECK_TEXT)";
        super::exec::powershell(SCRIPT, &[("DUODECK_TEXT", text)], limit).await?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (text, limit);
        bail!("computer actions require macOS or Windows")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_line_is_one_to_a_thousand_characters() {
        assert!(super::line(&json!({"text":"hello"})).is_ok());
        assert!(super::line(&json!({"text":"-v Alex hi"})).is_ok());
        assert!(super::line(&json!({"text":""})).is_err());
        assert!(super::line(&json!({})).is_err());
        assert!(super::line(&json!({"text":"x".repeat(1001)})).is_err());
    }
}
