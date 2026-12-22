//! Plugin files a paired phone uploads (`plugin.upload.*`, `plugin.sideload`): a `.streamDeckPlugin` the person
//! opened on the phone instead of one from the reviewed catalogue.
//!
//! The bytes arrive in order in chunks, are capped, and must hash to the SHA-256 the phone announced. From there
//! the bundle takes the catalogue's own path: zip limits and path containment, manifest validation, staging,
//! launch with the same minimal environment and registration token, the same removal. It is marked as
//! side-loaded inside its bundle, so every listing says that nobody reviewed it.
use super::{ApiError, Installer, emit_progress, extract_zip_safely, locate_bundle_root};
use crate::{
    host::{Host, Sender},
    model::{LaunchKind, Plugin},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Smaller than the catalogue's cap: the phone holds the file in memory and sends it over Wi-Fi.
pub const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Raw bytes per chunk; as base64 in JSON it stays well under the phone socket's 4 MiB message cap.
pub const CHUNK_BYTES: usize = 1024 * 1024;
const MAX_UPLOADS: usize = 4;
const UPLOAD_TTL: Duration = Duration::from_secs(15 * 60);
const UPLOAD_PREFIX: &str = ".upload-";
/// Inside the installed bundle, so it moves, rolls back and disappears with it.
const MARKER: &str = ".duodeck-sideloaded.json";

pub struct Upload {
    owner: Sender,
    dir: PathBuf,
    /// Closed before the folder is staged: Windows cannot rename a folder that holds an open file.
    file: Option<File>,
    hasher: Sha256,
    received: u64,
    size: u64,
    sha256: String,
    started: Instant,
}

impl Drop for Upload {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn invalid(message: &str) -> ApiError {
    ApiError::new("invalid_request", message)
}

fn failed(what: &str, e: impl std::fmt::Display) -> ApiError {
    ApiError::new("install_failed", format!("{what}: {e}"))
}

fn parse_sha256(value: &Value) -> Result<String, ApiError> {
    value
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| invalid("sha256 must be 64 hex digits"))
}

/// The archive hash recorded when a bundle was side-loaded; `None` for every other bundle.
pub fn marker(root: &Path) -> Option<String> {
    let marker: Value = serde_json::from_slice(&fs::read(root.join(MARKER)).ok()?).ok()?;
    parse_sha256(&marker["sha256"]).ok()
}

impl Installer {
    /// `{sizeBytes, sha256}` -> `{uploadId, chunkBytes}`. One upload per connection: a new one replaces it.
    pub(super) async fn handle_upload_start(
        &self,
        tx: &Sender,
        params: &Value,
    ) -> Result<Value, ApiError> {
        let size = params["sizeBytes"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("sizeBytes is required"))?;
        if size > MAX_UPLOAD_BYTES {
            return Err(ApiError::new(
                "too_large",
                format!("plugin files are limited to {MAX_UPLOAD_BYTES} bytes"),
            ));
        }
        let sha256 = parse_sha256(&params["sha256"])?;
        let mut uploads = self.uploads.lock().await;
        uploads.retain(|_, u| {
            !u.owner.is_closed() && !u.owner.same_channel(tx) && u.started.elapsed() < UPLOAD_TTL
        });
        if uploads.len() >= MAX_UPLOADS {
            return Err(ApiError::new("busy", "too many uploads in progress"));
        }
        fs::create_dir_all(&self.plugin_dir).map_err(|e| failed("create plugin dir", e))?;
        self.sweep_uploads(uploads.values().map(|u| u.dir.as_path()).collect());
        let id = uuid::Uuid::new_v4().to_string();
        let dir = self.plugin_dir.join(format!("{UPLOAD_PREFIX}{id}"));
        fs::create_dir(&dir).map_err(|e| failed("create upload dir", e))?;
        let file = match File::create(dir.join("plugin.zip")) {
            Ok(file) => file,
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(failed("create upload", e));
            }
        };
        uploads.insert(
            id.clone(),
            Upload {
                owner: tx.clone(),
                dir,
                file: Some(file),
                hasher: Sha256::new(),
                received: 0,
                size,
                sha256,
                started: Instant::now(),
            },
        );
        Ok(json!({ "uploadId": id, "chunkBytes": CHUNK_BYTES }))
    }

    /// Removes what an engine that stopped mid-upload left behind. A side-load in progress keeps its folder
    /// too: it is renamed to a staging name first.
    fn sweep_uploads(&self, live: Vec<&Path>) {
        let Ok(entries) = fs::read_dir(&self.plugin_dir) else {
            return;
        };
        for path in entries.flatten().map(|e| e.path()) {
            let ours = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(UPLOAD_PREFIX));
            if ours && !live.contains(&path.as_path()) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }

    /// `{uploadId, offset, data}` -> `{received}`. Chunks come in order; anything else ends the upload.
    pub(super) async fn handle_upload_chunk(
        &self,
        tx: &Sender,
        params: &Value,
    ) -> Result<Value, ApiError> {
        let id = params["uploadId"].as_str().unwrap_or("");
        let mut uploads = self.uploads.lock().await;
        let upload = uploads
            .get_mut(id)
            .filter(|u| u.owner.same_channel(tx))
            .ok_or_else(|| ApiError::new("not_found", "no such upload"))?;
        let written = write_chunk(upload, params);
        if written.is_err() {
            uploads.remove(id);
        }
        written.map(|received| json!({ "received": received }))
    }

    /// `{uploadId, sha256, replace?}` -> `{id, version, installed, updated, sideloaded, sha256}`.
    pub(super) async fn handle_sideload(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        params: &Value,
    ) -> Result<Value, ApiError> {
        let upload_id = params["uploadId"].as_str().unwrap_or("");
        let expected = parse_sha256(&params["sha256"])?;
        let replace = params["replace"].as_bool().unwrap_or(false);
        let mut upload = {
            let mut uploads = self.uploads.lock().await;
            if !uploads
                .get(upload_id)
                .is_some_and(|u| u.owner.same_channel(tx))
            {
                return Err(ApiError::new("not_found", "no such upload"));
            }
            uploads.remove(upload_id).expect("checked above")
        };
        if upload.received != upload.size {
            return Err(invalid("the upload is not complete"));
        }
        let actual = hex::encode(std::mem::take(&mut upload.hasher).finalize());
        if actual != upload.sha256 || actual != expected {
            return Err(ApiError::new(
                "checksum_mismatch",
                "the uploaded file does not match its sha256",
            ));
        }
        let mut file = upload.file.take().expect("open until staged");
        file.flush().map_err(|e| failed("save upload", e))?;
        drop(file);

        let _guard = self.install_lock.lock().await;
        let staged_dir = self
            .plugin_dir
            .join(format!(".staging-{}", uuid::Uuid::new_v4()));
        fs::rename(&upload.dir, &staged_dir).map_err(|e| failed("stage upload", e))?;
        let result = self
            .sideload_staged(shared, tx, &staged_dir, &actual, replace)
            .await;
        let _ = fs::remove_dir_all(&staged_dir);
        let event = if result.is_ok() {
            "plugin.sideload.installed"
        } else {
            "plugin.sideload.refused"
        };
        shared.lock().await.security.audit(event);
        result
    }

    async fn sideload_staged(
        &self,
        shared: &Arc<Mutex<Host>>,
        tx: &Sender,
        staged_dir: &Path,
        sha256: &str,
        replace: bool,
    ) -> Result<Value, ApiError> {
        let bundle = unpack_upload(staged_dir)?;
        let plugin = check_bundle(&bundle)?;
        let id = plugin.manifest.uuid.clone();
        emit_progress(tx, &id, "verifying", None, None, None);
        fs::write(bundle.join(MARKER), json!({ "sha256": sha256 }).to_string())
            .map_err(|e| failed("mark bundle", e))?;

        let existing = shared
            .lock()
            .await
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == id)
            .cloned();
        let updated = existing.is_some();
        let version = match existing {
            Some(_) if !replace => {
                return Err(ApiError::new(
                    "already_installed",
                    format!("plugin {id} is already installed"),
                ));
            }
            Some(existing) => {
                self.replace_staged(shared, tx, &existing, staged_dir, &bundle)
                    .await?
            }
            None => {
                self.install_staged(shared, tx, &id, staged_dir, &bundle)
                    .await?
            }
        };
        Ok(json!({
            "id": id,
            "version": version,
            "installed": true,
            "updated": updated,
            "sideloaded": true,
            "sha256": sha256,
        }))
    }
}

fn write_chunk(upload: &mut Upload, params: &Value) -> Result<u64, ApiError> {
    if params["offset"].as_u64() != Some(upload.received) {
        return Err(invalid("chunk out of order"));
    }
    let data = params["data"]
        .as_str()
        .and_then(|d| STANDARD.decode(d).ok())
        .filter(|d| !d.is_empty() && d.len() <= CHUNK_BYTES)
        .ok_or_else(|| invalid("chunk data must be 1 byte to 1 MiB of base64"))?;
    if upload.received + data.len() as u64 > upload.size {
        return Err(invalid("more data than announced"));
    }
    upload
        .file
        .as_mut()
        .expect("open until staged")
        .write_all(&data)
        .map_err(|e| failed("write upload", e))?;
    upload.hasher.update(&data);
    upload.received += data.len() as u64;
    Ok(upload.received)
}

/// Unpacks `<staged_dir>/plugin.zip` and returns the bundle folder, named `<id>.sdPlugin` in the archive or
/// after the manifest's `UUID`.
fn unpack_upload(staged_dir: &Path) -> Result<PathBuf, ApiError> {
    let unpacked = staged_dir.join("unpacked");
    extract_zip_safely(&staged_dir.join("plugin.zip"), &unpacked)
        .map_err(|e| ApiError::new("invalid_plugin", format!("not a usable archive: {e:#}")))?;
    // A manifest at the archive's root has no folder name to fall back to, so it must name itself.
    let name = fs::read(unpacked.join("manifest.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(strip_bom(&raw)).ok())
        .and_then(|m| m["UUID"].as_str().map(str::to_owned))
        .filter(|id| valid_id(id))
        .unwrap_or_else(|| "plugin".into());
    locate_bundle_root(&unpacked, &name)
        .map_err(|e| ApiError::new("invalid_plugin", format!("{e:#}")))
}

fn strip_bom(raw: &[u8]) -> &[u8] {
    raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)
}

/// Reverse-DNS plugin ids only: the id becomes a folder name.
fn valid_id(id: &str) -> bool {
    (3..=128).contains(&id.len())
        && id.contains('.')
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Everything a side-loaded bundle must be before it may be moved into place.
fn check_bundle(bundle: &Path) -> Result<Plugin, ApiError> {
    let raw = fs::read(bundle.join("manifest.json")).map_err(|e| failed("read manifest", e))?;
    if !looks_like_text(&raw) {
        return Err(protected());
    }
    let manifest: Value = serde_json::from_slice(strip_bom(&raw))
        .map_err(|_| ApiError::new("invalid_plugin", "manifest.json is not valid JSON"))?;
    if !supports_this_os(&manifest) {
        return Err(ApiError::new(
            "unsupported_os",
            format!("this plugin does not support {}", env::consts::OS),
        ));
    }
    let plugin = Plugin::discover_one(bundle)
        .map_err(|e| ApiError::new("invalid_plugin", format!("{e:#}")))?;
    let id = &plugin.manifest.uuid;
    if !valid_id(id) {
        return Err(ApiError::new("invalid_plugin", "invalid plugin id"));
    }
    // Our own ids vouch for our own code; a file nobody reviewed may not borrow them.
    if id == "com.duodeck" || id.starts_with("com.duodeck.") {
        return Err(ApiError::new(
            "invalid_plugin",
            "com.duodeck ids are reserved for DuoDeck's own plugins",
        ));
    }
    let code = plugin
        .launch_kind()
        .map_err(|e| ApiError::new("invalid_plugin", format!("{e:#}")))?;
    if let LaunchKind::NodeJs(script) = code {
        let head = read_head(&script).map_err(|e| failed("read plugin code", e))?;
        if !looks_like_text(&head) {
            return Err(protected());
        }
    }
    Ok(plugin)
}

/// Elgato's Marketplace encrypts the manifest and the code of protected plugins. DuoDeck never decrypts them.
fn protected() -> ApiError {
    ApiError::new(
        "protected_plugin",
        "this plugin is copy-protected (Elgato Marketplace DRM) and only runs in Elgato's app",
    )
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    File::open(path)?.take(4096).read_to_end(&mut head)?;
    Ok(head)
}

/// No control bytes and valid UTF-8 (a character cut by the read limit is fine): JSON and JavaScript, not ciphertext.
fn looks_like_text(bytes: &[u8]) -> bool {
    let valid = match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    valid
        && !bytes.is_empty()
        && !bytes
            .iter()
            .any(|b| *b < 0x20 && !matches!(*b, b'\t' | b'\n' | b'\r' | 0x0c))
}

/// The manifest's `OS` list names this system; a manifest without one is judged by its code path alone.
fn supports_this_os(manifest: &Value) -> bool {
    let Some(list) = manifest["OS"].as_array().filter(|l| !l.is_empty()) else {
        return true;
    };
    let wanted = match env::consts::OS {
        "macos" => "mac",
        other => other,
    };
    list.iter().any(|o| {
        o["Platform"]
            .as_str()
            .is_some_and(|p| p.eq_ignore_ascii_case(wanted))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(manifest: &[u8], code: &[u8]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("com.example.side.sdPlugin");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("manifest.json"), manifest).unwrap();
        fs::write(root.join("plugin.js"), code).unwrap();
        tmp
    }

    fn check(manifest: Value, code: &[u8]) -> Result<String, &'static str> {
        check_raw(manifest.to_string().as_bytes(), code)
    }

    fn check_raw(manifest: &[u8], code: &[u8]) -> Result<String, &'static str> {
        let tmp = bundle(manifest, code);
        check_bundle(&tmp.path().join("com.example.side.sdPlugin"))
            .map(|p| p.manifest.uuid)
            .map_err(|e| e.code)
    }

    fn manifest() -> Value {
        json!({
            "Name": "Side", "Version": "1.0", "Nodejs": { "Version": "20" },
            "CodePath": "plugin.js", "Actions": []
        })
    }

    #[test]
    fn a_plain_bundle_passes_and_takes_its_folder_name_as_id() {
        assert_eq!(
            check(manifest(), b"console.log('\xc3\xa9')").as_deref(),
            Ok("com.example.side")
        );
    }

    #[test]
    fn encrypted_manifest_or_code_is_refused_as_protected() {
        let cipher: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(37) ^ 0xa5).collect();
        assert_eq!(check_raw(&cipher, b"ok"), Err("protected_plugin"));
        assert_eq!(check(manifest(), &cipher), Err("protected_plugin"));
    }

    #[test]
    fn broken_json_is_invalid_not_protected() {
        assert_eq!(check_raw(b"{ nope", b"ok"), Err("invalid_plugin"));
    }

    #[test]
    fn other_systems_reserved_and_odd_ids_are_refused() {
        let mut other = manifest();
        other["OS"] = json!([{ "Platform": "amiga", "MinimumVersion": "1" }]);
        assert_eq!(check(other, b"ok"), Err("unsupported_os"));
        for id in [
            "com.duodeck.computer",
            "com.duodeck.x",
            "a/b.c",
            "..",
            "plain",
            "a..b",
        ] {
            let mut m = manifest();
            m["UUID"] = json!(id);
            assert_eq!(check(m, b"ok"), Err("invalid_plugin"), "{id}");
        }
    }

    #[test]
    fn the_marker_is_read_back_and_junk_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(marker(tmp.path()), None);
        fs::write(tmp.path().join(MARKER), "junk").unwrap();
        assert_eq!(marker(tmp.path()), None);
        let sha = "a".repeat(64);
        fs::write(tmp.path().join(MARKER), json!({"sha256": sha}).to_string()).unwrap();
        assert_eq!(marker(tmp.path()), Some(sha));
    }
}
