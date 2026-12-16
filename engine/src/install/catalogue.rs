use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::Arc};

pub const DEFAULT_CATALOGUE_JSON: &str = include_str!("../../../catalogue/catalogue.json");

#[derive(Clone, Debug)]
pub enum CatalogueSource {
    Embedded,
    /// Developer override (`--catalogue` / `DUODECK_CATALOGUE`): read as is, unsigned.
    File(PathBuf),
    /// Developer override: fetched as is, unsigned.
    Url(String),
    /// The default when a signing key is pinned: the signed remote catalogue (`remote.rs`).
    Signed(Arc<super::remote::SignedCatalogue>),
}

impl CatalogueSource {
    pub fn from_arg(value: &str) -> Self {
        if value.starts_with("http://") || value.starts_with("https://") {
            Self::Url(value.to_owned())
        } else {
            Self::File(PathBuf::from(value))
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Catalogue {
    pub schema_version: u32,
    pub updated_at: String,
    pub plugins: Vec<CataloguePlugin>,
    /// Update push for the desktop app and engine (read only from the signed catalogue).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineRelease>,
    /// The oldest phone app build that still works well with this catalogue's engines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppRelease>,
    /// Names, symbols and off switches the phone applies to buttons (docs/PROTOCOL.md, "Button looks").
    /// The engine reads nothing in it and only passes it on, whatever it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buttons: Option<serde_json::Value>,
}

/// `engine`: the newest desktop release, the oldest one still supported, and whether to install now.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineRelease {
    pub latest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<String>,
    #[serde(default)]
    pub urgent: bool,
}

/// `app`: the phone reads `minimumBuild` (through `engine.info`) to suggest a store update.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppRelease {
    pub minimum_build: u64,
}

/// A dotted release number such as `0.1.5` (1 to 4 numeric parts), or `None`.
pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    let mut parts = Vec::new();
    for part in text.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts.push(part.parse().ok()?);
    }
    (1..=4).contains(&parts.len()).then_some(parts)
}

/// True when `a` is an older release than `b`; false when either is not a release number.
pub fn version_lt(a: &str, b: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(a), parse_version(b)) else {
        return false;
    };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a < b
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CataloguePlugin {
    pub id: String,
    pub name: String,
    pub author: String,
    pub description: String,
    pub category: String,
    pub license: String,
    pub repository: String,
    pub version: String,
    pub runtime: String,
    pub os: Vec<String>,
    pub download: DownloadSpec,
    pub actions_count: usize,
    pub tested: TestedInfo,
    /// Where to fetch the plugin's own icon (a PNG on the plugin's repository, pinned to a commit).
    /// The engine downloads and caches it on first use; icons are not stored in the catalogue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// The plugin's icon as a PNG data URI. Filled in by the engine at runtime (installed bundle,
    /// cache or `icon_url`); a catalogue file may also carry one directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSpec {
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TestedInfo {
    pub status: String,
    pub os: Vec<String>,
    pub tested_at: Option<String>,
    pub engine_version: Option<String>,
    pub notes: String,
}

impl Catalogue {
    pub async fn load(source: &CatalogueSource, client: &reqwest::Client) -> Result<Self> {
        let raw = match source {
            CatalogueSource::Signed(signed) => return Ok(signed.current()),
            CatalogueSource::Embedded => DEFAULT_CATALOGUE_JSON.to_owned(),
            CatalogueSource::File(path) => fs::read_to_string(path)
                .with_context(|| format!("Read catalogue {}", path.display()))?,
            CatalogueSource::Url(url) => client
                .get(url)
                .send()
                .await
                .with_context(|| format!("Fetch catalogue {url}"))?
                .error_for_status()
                .with_context(|| format!("Catalogue HTTP error for {url}"))?
                .text()
                .await
                .context("Read catalogue response body")?,
        };
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let catalogue: Self = serde_json::from_str(raw).context("Parse catalogue JSON")?;
        if catalogue.schema_version != 1 {
            bail!(
                "unsupported catalogue schemaVersion {}",
                catalogue.schema_version
            );
        }
        if let Some(engine) = &catalogue.engine {
            if parse_version(&engine.latest).is_none() {
                bail!("engine.latest {:?} is not a release number", engine.latest);
            }
            if let Some(minimum) = &engine.minimum {
                if parse_version(minimum).is_none() {
                    bail!("engine.minimum {minimum:?} is not a release number");
                }
                if version_lt(&engine.latest, minimum) {
                    bail!("engine.minimum is above engine.latest");
                }
            }
        }
        if catalogue.app.as_ref().is_some_and(|a| a.minimum_build == 0) {
            bail!("app.minimumBuild must be at least 1");
        }
        for plugin in &catalogue.plugins {
            if plugin.id.is_empty()
                || plugin.id.contains('/')
                || plugin.id.contains('\\')
                || plugin.id.contains("..")
            {
                bail!("invalid catalogue plugin id: {}", plugin.id);
            }
            if !(plugin.download.url.starts_with("https://")
                || plugin.download.url.starts_with("http://"))
            {
                bail!("plugin {} has unsupported download scheme", plugin.id);
            }
            if plugin
                .icon_url
                .as_deref()
                .is_some_and(|u| !u.starts_with("https://"))
            {
                bail!("plugin {} icon_url must be https", plugin.id);
            }
            if plugin.download.sha256.len() != 64
                || !plugin
                    .download
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit())
            {
                bail!("plugin {} has invalid sha256", plugin.id);
            }
        }
        Ok(catalogue)
    }

    pub fn find(&self, id: &str) -> Option<&CataloguePlugin> {
        self.plugins.iter().find(|p| p.id == id)
    }
}
