pub mod catalogue;
pub mod remote;
pub mod sideload;
pub mod signature;

use crate::{
    computer,
    host::{Host, Sender},
    model::{LaunchKind, Plugin},
};
use anyhow::{Context, Result, bail};
use catalogue::{Catalogue, CataloguePlugin, CatalogueSource};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    process::{Child, Command},
    sync::Mutex,
};
use zip::ZipArchive;

const MAX_PLUGIN_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 20_000;

#[derive(Debug)]
struct ApiError {
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub struct Installer {
    pub plugin_dir: PathBuf,
    pub plugin_port: u16,
    pub catalogue_source: CatalogueSource,
    pub children: Arc<Mutex<HashMap<String, Child>>>,
    pub client: reqwest::Client,
    install_lock: Arc<Mutex<()>>,
    uploads: Mutex<HashMap<String, sideload::Upload>>,
}

impl Installer {
    pub fn new(plugin_dir: PathBuf, plugin_port: u16, catalogue_source: CatalogueSource) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(format!("DuoDeck-Engine/{}", env!("CARGO_PKG_VERSION")))
            // No overall timeout (archives can be large); a stalled connection must still fail, or it
            // would hold `install_lock` and block every other install, update and removal.
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("reqwest client");
        Self {
            plugin_dir,
            plugin_port,
            catalogue_source,
            children: Arc::new(Mutex::new(HashMap::new())),
            client,
            install_lock: Arc::new(Mutex::new(())),
            uploads: Mutex::new(HashMap::new()),
        }
    }

    pub async fn launch_all(&self, plugins: &[Plugin]) -> Result<()> {
        let mut children = self.children.lock().await;
        for plugin in plugins {
            match spawn_plugin(plugin, self.plugin_port) {
                Ok(child) => {
                    eprintln!("Launched {} (PID {:?})", plugin.manifest.uuid, child.id());
                    children.insert(plugin.manifest.uuid.clone(), child);
                }
                Err(err) => {
                    eprintln!("Failed to launch {}: {err:#}", plugin.manifest.uuid);
                }
            }
        }
        Ok(())
    }

    pub async fn stop_plugin(&self, id: &str) {
        revoke_plugin_tokens(id);
        let child = self.children.lock().await.remove(id);
        if let Some(mut child) = child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    pub async fn stop_all(&self) {
        let mut children = self.children.lock().await;
        for (_, mut child) in children.drain() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    /// Handles plugin management requests. Returns `Ok(true)` if the message type
    /// belongs to the plugin management surface (responses are sent on `tx`).
    pub fn is_request(msg_type: &str) -> bool {
        matches!(
            msg_type,
            "plugin.catalogue"
                | "catalogue.refresh"
                | "plugin.list"
                | "plugin.install"
                | "plugin.remove"
                | "plugin.update"
                | "plugin.upload.start"
                | "plugin.upload.chunk"
                | "plugin.sideload"
        )
    }

    pub async fn handle_request(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        identified: bool,
        msg: &Value,
    ) -> bool {
        let msg_type = msg["type"].as_str().unwrap_or("");
        if !Self::is_request(msg_type) {
            return false;
        }
        let Some(req_id) = msg.get("id").cloned() else {
            eprintln!("Plugin request {msg_type} missing id");
            return true;
        };
        if !identified {
            send_err(tx, &req_id, "invalid_request", "send hello first");
            return true;
        }
        let res = match msg_type {
            "plugin.catalogue" => self.handle_catalogue(shared).await,
            "catalogue.refresh" => self.handle_refresh().await,
            "plugin.list" => self.handle_list(shared).await,
            "plugin.install" => self.handle_install(shared, tx, &msg["params"]).await,
            "plugin.remove" => self.handle_remove(shared, tx, &msg["params"]).await,
            "plugin.update" => self.handle_update(shared, tx, &msg["params"]).await,
            "plugin.upload.start" => self.handle_upload_start(tx, &msg["params"]).await,
            "plugin.upload.chunk" => self.handle_upload_chunk(tx, &msg["params"]).await,
            "plugin.sideload" => self.handle_sideload(shared, tx, &msg["params"]).await,
            _ => unreachable!(),
        };
        match res {
            Ok(result) => {
                let _ = tx.send(json!({"id": req_id, "ok": true, "result": result}));
            }
            Err(err) => {
                send_err(tx, &req_id, err.code, &err.message);
            }
        }
        true
    }

    async fn handle_catalogue(
        &self,
        shared: &Arc<Mutex<Host>>,
    ) -> std::result::Result<Value, ApiError> {
        let mut cat = Catalogue::load(&self.catalogue_source, &self.client)
            .await
            .map_err(|e| ApiError::new("catalogue_unavailable", format!("{e:#}")))?;
        self.fill_icons(&mut cat, shared).await;
        serde_json::to_value(cat)
            .map_err(|e| ApiError::new("internal_error", format!("serialize catalogue: {e}")))
    }

    /// `catalogue.refresh`: a paired phone knows a newer plugin than this engine, so look now.
    async fn handle_refresh(&self) -> std::result::Result<Value, ApiError> {
        let unavailable =
            |e: anyhow::Error| ApiError::new("catalogue_unavailable", format!("{e:#}"));
        let changed = match &self.catalogue_source {
            CatalogueSource::Signed(signed) => signed
                .refresh_on_request(&self.client)
                .await
                .map_err(unavailable)?,
            _ => false, // the developer overrides are read afresh by every request
        };
        let current = Catalogue::load(&self.catalogue_source, &self.client)
            .await
            .map_err(unavailable)?;
        Ok(json!({ "updatedAt": current.updated_at, "changed": changed }))
    }

    /// Gives every catalogue entry its `icon`: the installed bundle's own icon, else the on-disk cache,
    /// else a download of `icon_url` (cached for next time). A failure leaves the field empty, so the
    /// phone shows a letter tile; it never fails the catalogue request.
    async fn fill_icons(&self, cat: &mut Catalogue, shared: &Arc<Mutex<Host>>) {
        let installed: HashMap<String, String> = shared
            .lock()
            .await
            .plugins
            .iter()
            .filter_map(|p| Some((p.manifest.uuid.clone(), p.plugin_icon()?)))
            .collect();
        let cache_dir = self.icon_cache_dir();
        let fetches = cat.plugins.iter_mut().map(|plugin| {
            let installed_icon = installed.get(&plugin.id).cloned();
            let cache_dir = cache_dir.clone();
            let client = self.client.clone();
            async move {
                if let Some(icon) = installed_icon {
                    plugin.icon = Some(icon);
                } else if plugin.icon.is_none()
                    && let Some(url) = plugin.icon_url.clone()
                {
                    plugin.icon = cached_icon(&client, &cache_dir, &url).await;
                }
            }
        });
        futures_util::future::join_all(fetches).await;
    }

    /// Downloaded catalogue icons live next to the plugin folder, not inside it.
    fn icon_cache_dir(&self) -> PathBuf {
        self.plugin_dir
            .parent()
            .unwrap_or(&self.plugin_dir)
            .join("CatalogueIcons")
    }

    async fn handle_list(&self, shared: &Arc<Mutex<Host>>) -> std::result::Result<Value, ApiError> {
        let list = shared.lock().await.plugin_list();
        Ok(json!({ "plugins": list }))
    }

    async fn handle_install(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        params: &Value,
    ) -> std::result::Result<Value, ApiError> {
        let id = parse_plugin_id(params)?;
        let _guard = self.install_lock.lock().await;

        if shared
            .lock()
            .await
            .plugins
            .iter()
            .any(|p| p.manifest.uuid == id)
        {
            return Err(ApiError::new(
                "already_installed",
                format!("plugin {id} is already installed; use plugin.update"),
            ));
        }

        let entry = self.lookup_installable(&id).await?;
        let (staged_dir, staged_bundle) = self.download_and_stage(&entry, tx).await?;

        let version = self
            .install_staged(shared, tx, &entry.id, &staged_dir, &staged_bundle)
            .await?;
        Ok(json!({ "id": entry.id, "version": version, "installed": true }))
    }

    /// Moves a staged, validated bundle into place, loads and launches it. Catalogue installs and
    /// side-loaded files both end here. The caller holds `install_lock`.
    async fn install_staged(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        id: &str,
        staged_dir: &Path,
        staged_bundle: &Path,
    ) -> std::result::Result<String, ApiError> {
        let target_dir = self.plugin_dir.join(format!("{id}.sdPlugin"));
        if target_dir.exists() {
            let _ = fs::remove_dir_all(staged_dir);
            return Err(ApiError::new(
                "already_installed",
                format!("bundle directory already exists for {id}"),
            ));
        }

        if let Err(e) = fs::rename(staged_bundle, &target_dir) {
            let _ = fs::remove_dir_all(staged_dir);
            return Err(ApiError::new(
                "install_failed",
                format!("move staged plugin into place: {e}"),
            ));
        }
        let _ = fs::remove_dir_all(staged_dir);

        emit_progress(tx, id, "starting", None, None, None);

        let plugin = match Plugin::discover_one(&target_dir) {
            Ok(p) => p,
            Err(e) => {
                let _ = fs::remove_dir_all(&target_dir);
                return Err(ApiError::new(
                    "install_failed",
                    format!("load installed plugin: {e:#}"),
                ));
            }
        };

        let version = plugin.manifest.version.clone();
        shared.lock().await.add_plugin(plugin.clone());

        match spawn_plugin(&plugin, self.plugin_port) {
            Ok(child) => {
                eprintln!("Launched {} (PID {:?})", plugin.manifest.uuid, child.id());
                self.children
                    .lock()
                    .await
                    .insert(plugin.manifest.uuid.clone(), child);
            }
            Err(e) => {
                shared.lock().await.remove_plugin(id);
                let _ = fs::remove_dir_all(&target_dir);
                return Err(ApiError::new(
                    "install_failed",
                    format!("launch installed plugin: {e:#}"),
                ));
            }
        }

        let _ = tx.send(json!({
            "type": "plugin.installed",
            "data": { "id": id, "version": version, "updated": false }
        }));

        Ok(version)
    }

    async fn handle_remove(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        params: &Value,
    ) -> std::result::Result<Value, ApiError> {
        let id = parse_plugin_id(params)?;
        let _guard = self.install_lock.lock().await;

        self.stop_plugin(&id).await;
        let removed = shared.lock().await.remove_plugin(&id);
        let Some(plugin) = removed else {
            return Err(ApiError::new(
                "not_found",
                format!("plugin {id} is not installed"),
            ));
        };

        let canonical_base = crate::model::canonical(&self.plugin_dir).map_err(|e| {
            ApiError::new("install_failed", format!("canonicalize plugin dir: {e}"))
        })?;
        if plugin.root.parent() != Some(canonical_base.as_path()) {
            return Err(ApiError::new(
                "install_failed",
                "refusing to delete plugin outside plugins directory",
            ));
        }

        fs::remove_dir_all(&plugin.root)
            .map_err(|e| ApiError::new("install_failed", format!("remove bundle: {e}")))?;

        let _ = tx.send(json!({
            "type": "plugin.removed",
            "data": { "id": id }
        }));

        Ok(json!({ "id": id, "removed": true }))
    }

    async fn handle_update(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        params: &Value,
    ) -> std::result::Result<Value, ApiError> {
        let id = parse_plugin_id(params)?;
        let _guard = self.install_lock.lock().await;

        let existing = shared
            .lock()
            .await
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == id)
            .cloned();
        let Some(existing) = existing else {
            return Err(ApiError::new(
                "not_found",
                format!("plugin {id} is not installed"),
            ));
        };

        let entry = self.lookup_installable(&id).await?;
        let previous_version = existing.manifest.version.clone();
        // A side-loaded copy is always replaced by the reviewed one, whatever version it claims.
        if previous_version == entry.version && existing.sideloaded.is_none() {
            return Ok(json!({
                "id": entry.id,
                "version": entry.version,
                "updated": false
            }));
        }

        let (staged_dir, staged_bundle) = self.download_and_stage(&entry, tx).await?;

        let version = self
            .replace_staged(shared, tx, &existing, &staged_dir, &staged_bundle)
            .await?;
        Ok(json!({
            "id": entry.id,
            "previousVersion": previous_version,
            "version": version,
            "updated": true
        }))
    }

    /// Swaps an installed plugin for a staged, validated bundle with the same id; the previous one
    /// comes back if the new one does not load or launch. The caller holds `install_lock`.
    async fn replace_staged(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        existing: &Plugin,
        staged_dir: &Path,
        staged_bundle: &Path,
    ) -> std::result::Result<String, ApiError> {
        let id = existing.manifest.uuid.as_str();
        let previous_version = existing.manifest.version.clone();
        self.stop_plugin(id).await;
        // The old process's socket cleans up asynchronously; free the id and close its
        // inspectors now so the new process can register without being rejected.
        shared.lock().await.drop_plugin_connection(id);
        let backup_dir = self
            .plugin_dir
            .join(format!(".backup-{id}-{}", uuid::Uuid::new_v4()));
        let target_dir = self.plugin_dir.join(format!("{id}.sdPlugin"));

        if existing.root.exists()
            && let Err(e) = fs::rename(&existing.root, &backup_dir)
        {
            let _ = fs::remove_dir_all(staged_dir);
            self.restart_previous(shared, existing).await;
            return Err(ApiError::new(
                "install_failed",
                format!("backup existing plugin: {e}"),
            ));
        }

        if let Err(e) = fs::rename(staged_bundle, &target_dir) {
            self.roll_back_update(shared, existing, &backup_dir, &target_dir)
                .await;
            let _ = fs::remove_dir_all(staged_dir);
            return Err(ApiError::new(
                "install_failed",
                format!("replace plugin bundle: {e}"),
            ));
        }
        let _ = fs::remove_dir_all(staged_dir);

        emit_progress(tx, id, "starting", None, None, None);

        // The previous bundle is kept until the new one has loaded and launched.
        let plugin = match Plugin::discover_one(&target_dir) {
            Ok(p) => p,
            Err(e) => {
                self.roll_back_update(shared, existing, &backup_dir, &target_dir)
                    .await;
                return Err(ApiError::new(
                    "install_failed",
                    format!("load updated plugin: {e:#}"),
                ));
            }
        };
        let version = plugin.manifest.version.clone();
        let child = match spawn_plugin(&plugin, self.plugin_port) {
            Ok(child) => child,
            Err(e) => {
                self.roll_back_update(shared, existing, &backup_dir, &target_dir)
                    .await;
                return Err(ApiError::new(
                    "install_failed",
                    format!("launch updated plugin: {e:#}"),
                ));
            }
        };
        shared.lock().await.add_plugin(plugin.clone());
        eprintln!("Launched {} (PID {:?})", plugin.manifest.uuid, child.id());
        self.children
            .lock()
            .await
            .insert(plugin.manifest.uuid.clone(), child);
        let _ = fs::remove_dir_all(&backup_dir);

        let _ = tx.send(json!({
            "type": "plugin.installed",
            "data": {
                "id": id,
                "version": version,
                "previousVersion": previous_version,
                "updated": true
            }
        }));

        Ok(version)
    }

    /// Puts the previous bundle back and relaunches it after a failed update.
    async fn roll_back_update(
        &self,
        shared: &Arc<Mutex<Host>>,
        existing: &Plugin,
        backup_dir: &Path,
        target_dir: &Path,
    ) {
        let _ = fs::remove_dir_all(target_dir);
        if backup_dir.exists() {
            if existing.root != target_dir {
                let _ = fs::remove_dir_all(&existing.root);
            }
            if let Err(e) = fs::rename(backup_dir, &existing.root) {
                eprintln!("Rollback of {} failed: {e}", existing.manifest.uuid);
                return;
            }
        }
        self.restart_previous(shared, existing).await;
    }

    async fn restart_previous(&self, shared: &Arc<Mutex<Host>>, existing: &Plugin) {
        shared.lock().await.add_plugin(existing.clone());
        match spawn_plugin(existing, self.plugin_port) {
            Ok(child) => {
                self.children
                    .lock()
                    .await
                    .insert(existing.manifest.uuid.clone(), child);
            }
            Err(e) => eprintln!("Relaunch of {} failed: {e:#}", existing.manifest.uuid),
        }
    }

    async fn lookup_installable(&self, id: &str) -> std::result::Result<CataloguePlugin, ApiError> {
        let cat = Catalogue::load(&self.catalogue_source, &self.client)
            .await
            .map_err(|e| ApiError::new("catalogue_unavailable", format!("{e:#}")))?;
        let Some(entry) = cat.find(id).cloned() else {
            return Err(ApiError::new(
                "not_found",
                format!("plugin {id} not found in catalogue"),
            ));
        };
        if !entry.os.iter().any(|o| o == env::consts::OS) {
            return Err(ApiError::new(
                "unsupported_os",
                format!("plugin {} does not support {}", entry.id, env::consts::OS),
            ));
        }
        if entry.runtime == "html" {
            return Err(ApiError::new(
                "unsupported_runtime",
                format!(
                    "plugin {} uses the legacy HTML runtime, which is not yet supported",
                    entry.id
                ),
            ));
        }
        Ok(entry)
    }

    async fn download_and_stage(
        &self,
        entry: &CataloguePlugin,
        tx: &Sender,
    ) -> std::result::Result<(PathBuf, PathBuf), ApiError> {
        fs::create_dir_all(&self.plugin_dir)
            .map_err(|e| ApiError::new("install_failed", format!("create plugin dir: {e}")))?;

        let staging_dir = self
            .plugin_dir
            .join(format!(".staging-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&staging_dir)
            .map_err(|e| ApiError::new("install_failed", format!("create staging dir: {e}")))?;

        let archive_path = staging_dir.join("plugin.zip");
        let result = self
            .download_verify_extract(entry, &staging_dir, &archive_path, tx)
            .await;
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging_dir);
        }
        result
    }

    async fn download_verify_extract(
        &self,
        entry: &CataloguePlugin,
        staging_dir: &Path,
        archive_path: &Path,
        tx: &Sender,
    ) -> std::result::Result<(PathBuf, PathBuf), ApiError> {
        let response = self
            .client
            .get(&entry.download.url)
            .send()
            .await
            .map_err(|e| ApiError::new("download_failed", format!("download {}: {e}", entry.id)))?
            .error_for_status()
            .map_err(|e| {
                ApiError::new(
                    "download_failed",
                    format!("HTTP error for {}: {e}", entry.id),
                )
            })?;

        let total_bytes = response
            .content_length()
            .or((entry.download.size_bytes > 0).then_some(entry.download.size_bytes));
        emit_progress(tx, &entry.id, "downloading", Some(0), total_bytes, Some(0));

        let mut file = File::create(archive_path)
            .map_err(|e| ApiError::new("install_failed", format!("create archive temp: {e}")))?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_reported: u64 = 0;
        let mut stream = response.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes =
                chunk.map_err(|e| ApiError::new("download_failed", format!("read chunk: {e}")))?;
            downloaded = downloaded.saturating_add(bytes.len() as u64);
            if downloaded > MAX_PLUGIN_ARCHIVE_BYTES {
                return Err(ApiError::new(
                    "download_failed",
                    "plugin archive exceeds 256 MiB limit",
                ));
            }
            hasher.update(&bytes);
            file.write_all(&bytes)
                .map_err(|e| ApiError::new("install_failed", format!("write archive: {e}")))?;

            let should_report = downloaded.saturating_sub(last_reported) >= 256 * 1024
                || total_bytes.is_some_and(|t| t > 0 && downloaded >= t);
            if should_report {
                last_reported = downloaded;
                let pct = total_bytes.and_then(|t| {
                    downloaded
                        .saturating_mul(100)
                        .checked_div(t)
                        .map(|p| p.min(100) as u8)
                });
                emit_progress(
                    tx,
                    &entry.id,
                    "downloading",
                    Some(downloaded),
                    total_bytes,
                    pct,
                );
            }
        }
        file.flush()
            .map_err(|e| ApiError::new("install_failed", format!("flush archive: {e}")))?;
        drop(file);

        emit_progress(
            tx,
            &entry.id,
            "verifying",
            Some(downloaded),
            total_bytes,
            Some(100),
        );

        let actual_sha = hex::encode(hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(&entry.download.sha256) {
            return Err(ApiError::new(
                "checksum_mismatch",
                format!(
                    "sha256 mismatch for {}: expected {}, got {}",
                    entry.id, entry.download.sha256, actual_sha
                ),
            ));
        }

        emit_progress(tx, &entry.id, "extracting", None, None, None);

        let unpack_dir = staging_dir.join("unpacked");
        extract_zip_safely(archive_path, &unpack_dir)
            .map_err(|e| ApiError::new("install_failed", format!("extract archive: {e:#}")))?;

        let bundle_root = locate_bundle_root(&unpack_dir, &entry.id)
            .map_err(|e| ApiError::new("install_failed", format!("{e:#}")))?;

        let discovered = Plugin::discover_one(&bundle_root)
            .map_err(|e| ApiError::new("install_failed", format!("validate bundle: {e:#}")))?;
        if discovered.manifest.uuid != entry.id {
            return Err(ApiError::new(
                "install_failed",
                format!(
                    "bundle manifest UUID {} does not match catalogue id {}",
                    discovered.manifest.uuid, entry.id
                ),
            ));
        }

        Ok((staging_dir.to_path_buf(), bundle_root))
    }
}

/// Per-launch registration tokens. The plugin's manifest UUID is public (it ships in the bundle and the
/// catalogue), so it cannot prove who is on the loopback socket; a random token passed only to the
/// spawned process as `-pluginUUID` can. Real Stream Deck also hands plugins an opaque id here.
static PLUGIN_TOKENS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::LazyLock::new(Default::default);

pub fn issue_plugin_token(manifest_uuid: &str) -> String {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut tokens = PLUGIN_TOKENS.lock().unwrap();
    // Tokens of earlier launches stay valid: only that (dead) process knew them, and a plugin the
    // engine restarts races its own old socket's cleanup.
    tokens.insert(token.clone(), manifest_uuid.to_owned());
    token
}

/// Forgets every registration token issued for a plugin (it was stopped, updated or removed).
fn revoke_plugin_tokens(manifest_uuid: &str) {
    PLUGIN_TOKENS
        .lock()
        .unwrap()
        .retain(|_, uuid| uuid != manifest_uuid);
}

/// The manifest UUID a registration token was issued for, if any.
pub fn resolve_plugin_token(token: &str) -> Option<String> {
    PLUGIN_TOKENS.lock().unwrap().get(token).cloned()
}

/// Variables a plugin may inherit. Everything else (shell profiles often export signing passwords
/// and API keys) stays with the engine.
const PLUGIN_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TZ",
    "SystemRoot",
    "windir",
    "TEMP",
    "TMP",
    "APPDATA",
    "LOCALAPPDATA",
    "USERPROFILE",
    "COMSPEC",
    "PATHEXT",
];

pub fn spawn_plugin(plugin: &Plugin, plugin_port: u16) -> Result<Child> {
    let info = json!({
        "application": {
            "font": "Arial",
            "language": "en",
            "platform": if cfg!(target_os = "windows") { "windows" } else if cfg!(target_os = "linux") { "linux" } else { "mac" },
            "platformVersion": "14.0",
            "version": "7.1.0"
        },
        "colors": {
            "buttonMouseOverBackgroundColor": "#333333",
            "buttonPressedBackgroundColor": "#222222",
            "buttonPressedBorderColor": "#ff8800",
            "buttonPressedTextColor": "#ffffff",
            "highlightColor": "#ff8800"
        },
        "devicePixelRatio": 2,
        "devices": [],
        "plugin": {
            "uuid": plugin.manifest.uuid,
            "version": plugin.manifest.version
        }
    });
    let args = [
        "-port".to_owned(),
        plugin_port.to_string(),
        "-pluginUUID".to_owned(),
        issue_plugin_token(&plugin.manifest.uuid),
        "-registerEvent".to_owned(),
        "registerPlugin".to_owned(),
        "-info".to_owned(),
        info.to_string(),
    ];

    let mut cmd = match plugin.launch_kind()? {
        LaunchKind::NodeJs(script) => {
            let mut c = Command::new(node_program());
            c.arg(script);
            c
        }
        LaunchKind::Native(binary) => {
            ensure_executable(&binary)?;
            Command::new(binary)
        }
    };

    cmd.env_clear();
    for key in PLUGIN_ENV_ALLOWLIST {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.args(&args)
        .current_dir(&plugin.root)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Launch {}", plugin.manifest.uuid))
}

#[cfg(unix)]
fn ensure_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    if mode & 0o111 == 0 {
        let mut perms = meta.permissions();
        perms.set_mode(mode | 0o755);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn parse_plugin_id(params: &Value) -> std::result::Result<String, ApiError> {
    let id = params["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && !s.contains('/')
                && !s.contains('\\')
                && !s.contains("..")
                && !s.starts_with('.')
        })
        .ok_or_else(|| ApiError::new("invalid_request", "valid plugin id is required"))?;
    if id == computer::PLUGIN_ID {
        return Err(ApiError::new(
            "invalid_request",
            "built-in computer plugin cannot be installed, updated, or removed",
        ));
    }
    Ok(id.to_owned())
}

fn emit_progress(
    tx: &Sender,
    id: &str,
    stage: &str,
    bytes_downloaded: Option<u64>,
    total_bytes: Option<u64>,
    percent: Option<u8>,
) {
    let mut data = json!({ "id": id, "stage": stage });
    if let Some(b) = bytes_downloaded {
        data["bytesDownloaded"] = json!(b);
    }
    if let Some(t) = total_bytes {
        data["totalBytes"] = json!(t);
    }
    if let Some(p) = percent {
        data["percent"] = json!(p);
    }
    let _ = tx.send(json!({ "type": "plugin.progress", "data": data }));
}

fn send_err(tx: &Sender, req_id: &Value, code: &str, message: &str) {
    let _ = tx.send(json!({
        "id": req_id,
        "ok": false,
        "error": { "code": code, "message": message }
    }));
}

fn extract_zip_safely(archive_path: &Path, dest: &Path) -> Result<()> {
    extract_zip_limited(archive_path, dest, MAX_EXTRACTED_BYTES, MAX_ARCHIVE_ENTRIES)
}

/// Where an entry goes inside the destination; `None` when it would leave it. Old Windows tools write `\\` between folders.
fn entry_path(name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.contains('\0') || name.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    let path = PathBuf::from(name);
    path.components()
        .all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
        .then_some(path)
}

/// The catalogue SHA-256 vouches for the archive, not for what it expands to: cap both the entry
/// count and the bytes actually written (declared sizes can lie).
fn extract_zip_limited(
    archive_path: &Path,
    dest: &Path,
    max_bytes: u64,
    max_entries: usize,
) -> Result<()> {
    fs::create_dir_all(dest)?;
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;
    if archive.len() > max_entries {
        bail!(
            "archive has too many entries ({} > {max_entries})",
            archive.len()
        );
    }
    let mut written: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel_path) = entry_path(entry.name()) else {
            bail!("archive entry escapes destination: {}", entry.name());
        };
        // Skip macOS AppleDouble / Finder metadata directories.
        if rel_path
            .components()
            .next()
            .is_some_and(|c| c.as_os_str() == "__MACOSX")
        {
            continue;
        }
        let out_path = dest.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&out_path)?;
            let remaining = max_bytes - written;
            let copied = io::copy(&mut io::Read::take(&mut entry, remaining + 1), &mut out)?;
            written += copied;
            if written > max_bytes {
                bail!("archive expands beyond {max_bytes} bytes");
            }
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                // Only preserve safe permission bits (rwx for user/group/other).
                let safe_mode = mode & 0o777;
                if safe_mode != 0 {
                    let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(safe_mode));
                }
            }
        }
    }
    Ok(())
}

fn locate_bundle_root(unpack_dir: &Path, plugin_id: &str) -> Result<PathBuf> {
    // Case 1: manifest.json directly at root of zip (wrap into <id>.sdPlugin).
    if unpack_dir.join("manifest.json").is_file() {
        let wrapped = unpack_dir
            .parent()
            .context("unpack_dir has no parent")?
            .join(format!("{plugin_id}.sdPlugin"));
        fs::rename(unpack_dir, &wrapped)?;
        return Ok(wrapped);
    }

    // Case 2: single top-level *.sdPlugin directory (or nested one level down).
    let mut candidates = Vec::new();
    for entry in fs::read_dir(unpack_dir)? {
        let path = entry?.path();
        if path.is_dir() && path.join("manifest.json").is_file() {
            candidates.push(path);
        } else if path.is_dir() {
            for sub in fs::read_dir(&path)? {
                let sub_path = sub?.path();
                if sub_path.is_dir() && sub_path.join("manifest.json").is_file() {
                    candidates.push(sub_path);
                }
            }
        }
    }
    if candidates.len() != 1 {
        bail!(
            "expected exactly one plugin bundle in archive, found {}",
            candidates.len()
        );
    }
    Ok(candidates.remove(0))
}

#[cfg(test)]
mod tests;

/// Node for JS plugins: `DUODECK_NODE`, else the Node bundled in the app
/// (`node` beside this engine; `node.exe` on Windows), else `node` on PATH.
fn node_program() -> std::ffi::OsString {
    if let Some(node) = env::var_os("DUODECK_NODE") {
        return node;
    }
    let bundled = env::current_exe()
        .ok()
        .and_then(|exe| {
            let name = if cfg!(windows) { "node.exe" } else { "node" };
            exe.parent().map(|dir| dir.join(name))
        })
        .filter(|node| node.is_file());
    bundled.map_or_else(|| "node".into(), Into::into)
}

const MAX_CATALOGUE_ICON_BYTES: usize = 256 * 1024;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A catalogue icon as a PNG data URI: from the cache when present, else downloaded (5 s, 256 KiB,
/// PNG only) and cached under a name derived from the URL, so a new pinned URL is a new file.
async fn cached_icon(client: &reqwest::Client, cache_dir: &Path, url: &str) -> Option<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let path = cache_dir.join(format!("{}.png", &hex::encode(Sha256::digest(url))[..24]));
    let bytes = match fs::read(&path) {
        Ok(bytes) if bytes.starts_with(PNG_MAGIC) && bytes.len() <= MAX_CATALOGUE_ICON_BYTES => {
            bytes
        }
        _ => {
            let bytes = fetch_icon(client, url).await?;
            if fs::create_dir_all(cache_dir).is_ok() {
                let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
                if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, &path).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            }
            bytes
        }
    };
    Some(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

async fn fetch_icon(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let work = async {
        let mut response = client.get(url).send().await.ok()?.error_for_status().ok()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_CATALOGUE_ICON_BYTES {
                return None;
            }
        }
        bytes.starts_with(PNG_MAGIC).then_some(bytes)
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), work)
        .await
        .ok()
        .flatten()
}
