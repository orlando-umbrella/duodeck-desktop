use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Manifest {
    #[serde(rename = "UUID", default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    /// What the plugin does (the manifest's `Description`); an action with no tooltip of its own is described by it.
    #[serde(default)]
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub code_path: String,
    #[serde(default)]
    pub code_path_mac: Option<String>,
    #[serde(default)]
    pub code_path_win: Option<String>,
    #[serde(default)]
    pub code_path_lin: Option<String>,
    #[serde(default)]
    pub code_paths: BTreeMap<String, String>,
    pub nodejs: Option<Value>,
    #[serde(default)]
    pub property_inspector_path: Option<String>,
    /// The plugin's own icon (shown in the plugin list), a path without or with extension.
    #[serde(default)]
    pub icon: Option<String>,
    pub actions: Vec<Action>,
}
#[derive(Clone, Debug)]
pub enum LaunchKind {
    NodeJs(PathBuf),
    Native(PathBuf),
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Action {
    #[serde(rename = "UUID")]
    pub uuid: String,
    #[serde(default)]
    pub states: Vec<Value>,
    #[serde(default)]
    pub name: String,
    /// What pressing it does (the manifest's `Tooltip`).
    #[serde(default)]
    pub tooltip: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default = "keypad_controllers")]
    pub controllers: Vec<String>,
    #[serde(default)]
    pub encoder: Value,
    #[serde(default)]
    pub property_inspector_path: Option<String>,
    /// DuoDeck's extension: declared settings, icon and live face (`declared.rs`).
    #[serde(rename = "DuoDeck", default)]
    pub duodeck: Option<crate::declared::Declared>,
}
type ImageCache =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(usize, String), Option<String>>>>;
#[derive(Clone)]
pub struct Plugin {
    pub root: PathBuf,
    pub manifest: Manifest,
    /// The SHA-256 of the archive a phone uploaded, when this bundle did not come from the catalogue
    /// (`install/sideload.rs`).
    pub sideloaded: Option<String>,
    /// Data URLs by (size cap, manifest name). engine.info is rebuilt every second per phone, so files
    /// are read and base64-encoded once. A reinstalled plugin is a new `Plugin` with an empty cache.
    images: ImageCache,
}
impl Plugin {
    pub fn discover_one(root: &Path) -> Result<Self> {
        let raw = fs::read(root.join("manifest.json"))?;
        // Some editors save a UTF-8 byte order mark, which Elgato's app accepts.
        let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        let mut manifest: Manifest = serde_json::from_slice(raw)?;
        if manifest.uuid.is_empty() {
            manifest.uuid = root
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .context("manifest missing UUID and folder stem")?
                .to_owned();
        }
        for action in &manifest.actions {
            if let Some(declared) = &action.duodeck {
                declared
                    .validate()
                    .with_context(|| format!("action {}: DuoDeck", action.uuid))?;
            }
        }
        let plugin = Self {
            root: canonical(root)?,
            manifest,
            sideloaded: crate::install::sideload::marker(root),
            images: Default::default(),
        };
        plugin.launch_kind()?;
        Ok(plugin)
    }
    pub fn discover(dir: &Path) -> Result<Vec<Self>> {
        fs::create_dir_all(dir)?;
        let mut plugins = Vec::new();
        for entry in fs::read_dir(dir)? {
            let root = entry?.path();
            if root.extension().is_none_or(|x| x != "sdPlugin") {
                continue;
            }
            match Self::discover_one(&root) {
                Ok(plugin) => plugins.push(plugin),
                Err(err) => eprintln!("Skipping {}: {err:#}", root.display()),
            }
        }
        Ok(plugins)
    }
    pub fn launch_kind(&self) -> Result<LaunchKind> {
        let m = &self.manifest;
        let os_path = if cfg!(target_os = "macos") {
            m.code_path_mac.as_deref()
        } else if cfg!(target_os = "windows") {
            m.code_path_win.as_deref()
        } else {
            m.code_path_lin.as_deref()
        }
        .filter(|s| !s.is_empty());

        if m.nodejs.is_some() {
            let rel = os_path
                .or_else(|| (!m.code_path.is_empty()).then_some(m.code_path.as_str()))
                .context("Node.js plugin missing CodePath")?;
            return Ok(LaunchKind::NodeJs(self.file(rel)?));
        }

        let target_triples: &[&str] = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            &["aarch64-apple-darwin", "x86_64-apple-darwin"]
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            &["x86_64-apple-darwin"]
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            &["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"]
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            &["aarch64-unknown-linux-gnu"]
        } else {
            &["x86_64-unknown-linux-gnu"]
        };

        let rel = target_triples
            .iter()
            .find_map(|triple| m.code_paths.get(*triple).map(String::as_str))
            .filter(|s| !s.is_empty())
            .or(os_path)
            .or_else(|| (!m.code_path.is_empty()).then_some(m.code_path.as_str()))
            .context("plugin has no executable CodePath for this OS")?;

        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".html") || lower.ends_with(".htm") {
            bail!("HTML plugin runtime is not supported");
        }
        Ok(LaunchKind::Native(self.file(rel)?))
    }
    pub fn file(&self, name: &str) -> Result<PathBuf> {
        let path = canonical(&self.root.join(name))?;
        if !path.starts_with(&self.root) {
            bail!("plugin path escapes bundle");
        }
        Ok(path)
    }
    /// A manifest image as a data URL. Prefers `name@2x.png`, then `name.png`, then SVG/JPEG/GIF.
    pub fn image(&self, name: &str) -> Option<String> {
        self.cached_image(name, usize::MAX)
    }
    /// Same, but skips files over `cap` bytes: capability payloads must stay small.
    fn cached_image(&self, name: &str, cap: usize) -> Option<String> {
        let key = (cap, name.to_owned());
        if let Some(hit) = self.images.lock().unwrap().get(&key) {
            return hit.clone();
        }
        let loaded = self.load_image(name, cap);
        self.images.lock().unwrap().insert(key, loaded.clone());
        loaded
    }
    fn load_image(&self, name: &str, cap: usize) -> Option<String> {
        if name.starts_with("data:image/") {
            return Some(name.to_owned());
        }
        if name.is_empty() {
            return None;
        }
        // Manifest images usually omit the extension; `.png` names may also have an @2x sibling.
        let stem = name.strip_suffix(".png").unwrap_or(name);
        for candidate in [
            format!("{stem}@2x.png"),
            format!("{stem}.png"),
            name.to_owned(),
            format!("{name}.svg"),
            format!("{name}.jpg"),
        ] {
            let Ok(path) = self.file(&candidate) else {
                continue;
            };
            let mime = match path.extension().and_then(|e| e.to_str()) {
                Some("png") => "image/png",
                Some("svg") => "image/svg+xml",
                Some("jpg" | "jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                _ => continue,
            };
            let Ok(bytes) = fs::read(&path) else { continue };
            if bytes.len() > cap {
                continue;
            }
            return Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)));
        }
        None
    }
    /// The plugin's icon for lists: manifest `Icon`, else its first action's icon.
    pub fn plugin_icon(&self) -> Option<String> {
        self.manifest
            .icon
            .as_deref()
            .and_then(|i| self.cached_image(i, ICON_CAP))
            .or_else(|| {
                self.manifest
                    .actions
                    .iter()
                    .find_map(|a| self.action_icon(a))
            })
    }
    /// An action's list icon: `Icon`, else its key image, so the picker never shows a blank.
    pub fn action_icon(&self, action: &Action) -> Option<String> {
        self.cached_image(&action.icon, ICON_CAP)
            .or_else(|| self.key_image(action))
    }
    /// What the key looks like by default: the first state that has an `Image`.
    pub fn key_image(&self, action: &Action) -> Option<String> {
        action.states.iter().find_map(|s| {
            s["Image"]
                .as_str()
                .and_then(|n| self.cached_image(n, ICON_CAP))
        })
    }
}
/// Icons embedded in engine.info stay under 256 KiB each.
const ICON_CAP: usize = 256 * 1024;
#[derive(Clone, Deserialize)]
pub struct Profile {
    pub name: String,
    pub keys: BTreeMap<usize, String>,
}
impl Profile {
    pub fn load(path: &Path, plugins: &[Plugin]) -> Result<Self> {
        let profile: Self = serde_json::from_slice(
            &fs::read(path).with_context(|| format!("Read profile {}", path.display()))?,
        )?;
        for (position, action) in &profile.keys {
            if !plugins
                .iter()
                .any(|p| p.manifest.actions.iter().any(|a| &a.uuid == action))
            {
                bail!("profile key {position}: action {action} is not installed");
            }
        }
        Ok(profile)
    }
}
#[derive(Clone, Deserialize)]
pub struct Geometry {
    pub rows: usize,
    pub columns: usize,
    pub dials: usize,
    pub strip: bool,
}
impl Geometry {
    pub fn validate(&self) -> Result<()> {
        if self.rows == 0
            || self.columns == 0
            || self.rows > 32
            || self.columns > 32
            || self.rows * self.columns > 256
        {
            bail!("geometry must have 1..256 keys, at most 32 rows/columns");
        }
        if self.dials > 32 || (self.strip && self.dials == 0) {
            bail!("geometry supports at most 32 dials; strip requires dials");
        }
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
pub struct Store {
    pub engine_id: String,
    #[serde(default)]
    pub instances: BTreeMap<String, Value>,
    #[serde(default)]
    pub globals: BTreeMap<String, Value>,
}
impl Store {
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => {
                let store: Self = serde_json::from_slice(&bytes)
                    .context("Invalid settings file (refusing to overwrite)")?;
                uuid::Uuid::parse_str(&store.engine_id)
                    .context("Invalid engine ID in settings file")?;
                Ok(store)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                engine_id: uuid::Uuid::new_v4().to_string(),
                instances: BTreeMap::new(),
                globals: BTreeMap::new(),
            }),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // settings.json holds plugin settings (tokens, keys): user-only, unique temp file, synced.
        crate::security::private_write(path, &serde_json::to_vec_pretty(self)?)
    }
}
#[derive(Clone)]
pub struct Visual {
    pub image: Option<String>,
    pub title: Option<String>,
    pub style: Value,
}
impl Visual {
    pub fn from_manifest(plugin: &Plugin, state: &Value) -> Self {
        Self {
            image: state["Image"].as_str().and_then(|n| plugin.image(n)),
            title: state["Title"].as_str().map(str::to_owned),
            style: state.clone(),
        }
    }
    pub fn render(&self, position: usize) -> Value {
        json!({"position": position, "image": self.image, "title": self.title})
    }
}

fn keypad_controllers() -> Vec<String> {
    vec!["Keypad".into()]
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibleSlot {
    pub slot_id: String,
    pub position: usize,
    pub controller: String,
    pub action: String,
    pub settings: Value,
    pub state: usize,
    /// The last `slot.settings` revision the phone had seen for this slot; absent on a first show.
    #[serde(default)]
    pub rev: Option<u64>,
}

/// `canonicalize`, minus the `\\?\` prefix Windows puts on the result: Node and most tools cannot open such paths.
pub fn canonical(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let path = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(plain) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && !plain.starts_with("UNC\\")
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(path)
}
