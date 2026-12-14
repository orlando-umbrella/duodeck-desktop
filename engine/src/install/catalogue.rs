use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

pub const DEFAULT_CATALOGUE_JSON: &str = include_str!("../../../catalogue/catalogue.json");

#[derive(Clone, Debug)]
pub enum CatalogueSource {
    Embedded,
    File(PathBuf),
    Url(String),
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
