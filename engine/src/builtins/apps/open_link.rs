//! Opens an http(s) link in the default browser.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "open-link",
    name: "Open link",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"url","type":"text","label":"Link","required":true}],"Icon":"link"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

async fn run(settings: &Value) -> Result<()> {
    let url = crate::computer::text(settings, "url")?;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("url must use http(s)");
    }
    crate::computer::open_url(url).await
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn only_http_links_open() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "-a Calculator",
            "",
        ] {
            assert!(
                super::run(&serde_json::json!({ "url": url }))
                    .await
                    .is_err(),
                "{url}"
            );
        }
    }
}
