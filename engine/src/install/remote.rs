//! The signed remote catalogue: new first-party plugins reach every engine without an engine release.
//!
//! The engine fetches `catalogue.json` and `catalogue.json.sig` (the base64 Ed25519 signature of the
//! exact bytes of `catalogue.json`) from GitHub Pages, checks the signature against [`PUBLIC_KEY`], and
//! keeps the last good pair on disk. It refreshes at start and every 6 hours. A catalogue that is
//! unsigned, badly signed, unparseable, or older than the one in use (lower `schemaVersion`, or the same
//! `schemaVersion` with an earlier `updatedAt`) is ignored; the engine keeps what it had, and with
//! nothing better it uses the copy built into the engine. Plugin downloads keep their own SHA-256 and
//! size pins, so a catalogue can only point at archives it also vouches for byte for byte.
use super::catalogue::{AppRelease, Catalogue, DEFAULT_CATALOGUE_JSON, EngineRelease};
use super::signature::{self, PUBLIC_KEY_LEN, SIGNATURE_LEN};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

/// The catalogue signing public key (base64, 32 bytes), pinned in the engine. Empty means remote
/// catalogues are off and the engine uses its built-in copy only. The private half is the login
/// keychain item "DuoDeck catalogue signing key" on the release Mac (`tools/sign-catalogue`).
pub const PUBLIC_KEY: &str = "6Eztg8nrUqfZd3Q3PjXnsL0NLtQJZWZKtgSjTfft0rU=";
pub const CATALOGUE_URL: &str =
    "https://orlando-umbrella.github.io/duodeck-desktop/catalogue/catalogue.json";
pub const REFRESH_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_CATALOGUE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// The pinned key, or `None` when none is configured (remote catalogues off).
pub fn pinned_key() -> Option<[u8; PUBLIC_KEY_LEN]> {
    parse_public_key(PUBLIC_KEY).ok()
}

pub fn parse_public_key(text: &str) -> Result<[u8; PUBLIC_KEY_LEN]> {
    let bytes = STANDARD
        .decode(text.trim())
        .context("public key is not base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("public key must be 32 bytes"))
}

fn parse_signature(text: &[u8]) -> Result<[u8; SIGNATURE_LEN]> {
    let text = std::str::from_utf8(text).context("signature is not text")?;
    let bytes = STANDARD
        .decode(text.trim())
        .context("signature is not base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature must be 64 bytes"))
}

/// `updatedAt` must be `YYYY-MM-DDTHH:MM:SSZ` (UTC), so ordering the strings orders the instants.
fn check_timestamp(value: &str) -> Result<()> {
    let b = value.as_bytes();
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    let ok = b.len() == 20
        && digits.iter().all(|&i| b[i].is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'Z';
    if !ok {
        bail!("updatedAt must look like 2026-12-15T10:00:00Z, not {value:?}");
    }
    Ok(())
}

/// True when `candidate` is strictly newer than `current`.
fn is_newer(candidate: &Catalogue, current: &Catalogue) -> bool {
    (candidate.schema_version, candidate.updated_at.as_str())
        > (current.schema_version, current.updated_at.as_str())
}

/// Parses and checks a signed catalogue: signature first (over the raw bytes), then the content.
pub fn verify_signed(
    public_key: &[u8; PUBLIC_KEY_LEN],
    json: &[u8],
    signature_file: &[u8],
) -> Result<Catalogue> {
    let signature = parse_signature(signature_file)?;
    if !signature::verify(public_key, json, &signature) {
        bail!("catalogue signature does not verify");
    }
    let text = std::str::from_utf8(json).context("catalogue is not UTF-8")?;
    let catalogue = Catalogue::parse(text)?;
    check_timestamp(&catalogue.updated_at)?;
    Ok(catalogue)
}

#[derive(Debug)]
pub struct SignedCatalogue {
    public_key: [u8; PUBLIC_KEY_LEN],
    url: String,
    cache_dir: PathBuf,
    current: RwLock<Catalogue>,
}

impl SignedCatalogue {
    /// Starts from the built-in catalogue, then the on-disk cache when it still verifies and is newer.
    pub fn new(public_key: [u8; PUBLIC_KEY_LEN], url: String, cache_dir: PathBuf) -> Self {
        let embedded = Catalogue::parse(DEFAULT_CATALOGUE_JSON).expect("built-in catalogue parses");
        let this = Self {
            public_key,
            url,
            cache_dir,
            current: RwLock::new(embedded),
        };
        match this.read_cache() {
            Ok(Some(cached)) => {
                let mut current = this.current.write().unwrap();
                if is_newer(&cached, &current) {
                    *current = cached;
                }
            }
            Ok(None) => {}
            Err(err) => eprintln!("Ignoring cached catalogue: {err:#}"),
        }
        this
    }

    pub fn current(&self) -> Catalogue {
        self.current.read().unwrap().clone()
    }

    /// The update push of the catalogue in use (cheap: `engine.info` asks every second).
    pub fn releases(&self) -> (Option<EngineRelease>, Option<AppRelease>) {
        let current = self.current.read().unwrap();
        (current.engine.clone(), current.app.clone())
    }

    fn json_path(&self) -> PathBuf {
        self.cache_dir.join("catalogue.json")
    }
    fn sig_path(&self) -> PathBuf {
        self.cache_dir.join("catalogue.json.sig")
    }

    fn read_cache(&self) -> Result<Option<Catalogue>> {
        let (Ok(json), Ok(sig)) = (fs::read(self.json_path()), fs::read(self.sig_path())) else {
            return Ok(None);
        };
        // Re-verified on every start: the cache is only as trusted as its signature.
        verify_signed(&self.public_key, &json, &sig).map(Some)
    }

    /// Takes a fetched pair. Returns `Ok(true)` when it replaced the catalogue in use, `Ok(false)` when
    /// it verified but is not newer, and an error when it must not be trusted.
    pub fn accept(&self, json: &[u8], signature_file: &[u8]) -> Result<bool> {
        let candidate = verify_signed(&self.public_key, json, signature_file)?;
        let mut current = self.current.write().unwrap();
        if !is_newer(&candidate, &current) {
            if (candidate.schema_version, candidate.updated_at.as_str())
                < (current.schema_version, current.updated_at.as_str())
            {
                bail!(
                    "catalogue {} is older than the one in use ({}); rollback refused",
                    candidate.updated_at,
                    current.updated_at
                );
            }
            return Ok(false);
        }
        write_atomic(&self.cache_dir, &self.json_path(), json)?;
        write_atomic(&self.cache_dir, &self.sig_path(), signature_file)?;
        *current = candidate;
        Ok(true)
    }

    pub async fn refresh(&self, client: &reqwest::Client) -> Result<bool> {
        let work = async {
            let json = fetch_capped(client, &self.url, MAX_CATALOGUE_BYTES).await?;
            let sig =
                fetch_capped(client, &format!("{}.sig", self.url), MAX_SIGNATURE_BYTES).await?;
            Ok::<_, anyhow::Error>((json, sig))
        };
        let (json, sig) = tokio::time::timeout(FETCH_TIMEOUT, work)
            .await
            .context("catalogue fetch timed out")??;
        self.accept(&json, &sig)
    }

    /// Refreshes now and every [`REFRESH_EVERY`] for the life of the engine. Failures are logged and
    /// leave the catalogue in use untouched.
    pub fn spawn_refresh(self: Arc<Self>, client: reqwest::Client) {
        tokio::spawn(async move {
            loop {
                match self.refresh(&client).await {
                    Ok(true) => eprintln!(
                        "Catalogue updated to {}",
                        self.current.read().unwrap().updated_at
                    ),
                    Ok(false) => {}
                    Err(err) => eprintln!("Catalogue refresh: {err:#}"),
                }
                tokio::time::sleep(REFRESH_EVERY).await;
            }
        });
    }
}

async fn fetch_capped(client: &reqwest::Client, url: &str, cap: usize) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("fetch {url}"))?
        .error_for_status()
        .with_context(|| format!("HTTP error for {url}"))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("read body")? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > cap {
            bail!("{url} is larger than {cap} bytes");
        }
    }
    Ok(bytes)
}

fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::signature::test_sign;
    use serde_json::json;

    const SEED: [u8; 32] = [42; 32];

    fn catalogue_json(updated_at: &str, schema_version: u32) -> Vec<u8> {
        let mut value: serde_json::Value = serde_json::from_str(DEFAULT_CATALOGUE_JSON).unwrap();
        value["updatedAt"] = updated_at.into();
        value["schemaVersion"] = schema_version.into();
        value["plugins"].as_array_mut().unwrap().truncate(1);
        serde_json::to_vec_pretty(&value).unwrap()
    }

    fn signed(updated_at: &str) -> (Vec<u8>, Vec<u8>, [u8; 32]) {
        let json = catalogue_json(updated_at, 1);
        let (key, sig) = test_sign(&SEED, &json);
        (json, STANDARD.encode(sig).into_bytes(), key)
    }

    fn store(dir: &Path) -> SignedCatalogue {
        let (_, _, key) = signed("2100-01-01T00:00:00Z");
        SignedCatalogue::new(key, "https://example.invalid/c.json".into(), dir.into())
    }

    #[test]
    fn starts_from_the_embedded_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let embedded = Catalogue::parse(DEFAULT_CATALOGUE_JSON).unwrap();
        assert_eq!(store(dir.path()).current(), embedded);
    }

    #[test]
    fn accepts_a_newer_signed_catalogue_and_caches_it() {
        let dir = tempfile::tempdir().unwrap();
        let (json, sig, _) = signed("2100-01-01T00:00:00Z");
        let s = store(dir.path());
        assert!(s.accept(&json, &sig).unwrap());
        assert_eq!(s.current().updated_at, "2100-01-01T00:00:00Z");
        assert_eq!(s.current().plugins.len(), 1);
        // A fresh engine starts from the cache.
        assert_eq!(
            store(dir.path()).current().updated_at,
            "2100-01-01T00:00:00Z"
        );
        // The same catalogue again changes nothing.
        assert!(!s.accept(&json, &sig).unwrap());
    }

    #[test]
    fn refuses_unsigned_badly_signed_and_foreign_catalogues() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        let (json, sig, _) = signed("2100-01-01T00:00:00Z");
        assert!(s.accept(&json, b"").is_err());
        assert!(s.accept(&json, b"not base64!").is_err());
        let mut tampered = json.clone();
        let at = tampered.iter().position(|b| *b == b'2').unwrap();
        tampered[at] = b'3';
        assert!(s.accept(&tampered, &sig).is_err());
        let (_, foreign) = test_sign(&[9; 32], &json);
        assert!(
            s.accept(&json, STANDARD.encode(foreign).as_bytes())
                .is_err()
        );
        assert_eq!(
            s.current(),
            Catalogue::parse(DEFAULT_CATALOGUE_JSON).unwrap()
        );
        assert!(!dir.path().join("catalogue.json").exists());
    }

    #[test]
    fn refuses_rollback_to_an_older_or_lower_schema_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        let (new, new_sig, _) = signed("2100-01-02T00:00:00Z");
        assert!(s.accept(&new, &new_sig).unwrap());
        let (old, old_sig, _) = signed("2100-01-01T00:00:00Z");
        assert!(s.accept(&old, &old_sig).is_err());
        // Older than the built-in copy is refused too.
        let (ancient, ancient_sig, _) = signed("2001-01-01T00:00:00Z");
        let fresh_dir = tempfile::tempdir().unwrap();
        assert!(
            store(fresh_dir.path())
                .accept(&ancient, &ancient_sig)
                .is_err()
        );
        // An unsupported schemaVersion never parses, signed or not.
        let v2 = catalogue_json("2100-01-03T00:00:00Z", 2);
        let (_, v2_sig) = test_sign(&SEED, &v2);
        assert!(s.accept(&v2, STANDARD.encode(v2_sig).as_bytes()).is_err());
        assert_eq!(s.current().updated_at, "2100-01-02T00:00:00Z");
    }

    #[test]
    fn refuses_timestamps_that_do_not_order_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        for bad in [
            "2100-01-01",
            "2100-01-01T00:00:00+01:00",
            "2100-1-01T00:00:00Z",
        ] {
            let json = catalogue_json(bad, 1);
            let (_, sig) = test_sign(&SEED, &json);
            assert!(
                s.accept(&json, STANDARD.encode(sig).as_bytes()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_tampered_cache_is_ignored_on_start() {
        let dir = tempfile::tempdir().unwrap();
        let (json, sig, _) = signed("2100-01-01T00:00:00Z");
        assert!(store(dir.path()).accept(&json, &sig).unwrap());
        let mut tampered = json.clone();
        tampered.extend_from_slice(b"\n");
        fs::write(dir.path().join("catalogue.json"), tampered).unwrap();
        assert_eq!(
            store(dir.path()).current(),
            Catalogue::parse(DEFAULT_CATALOGUE_JSON).unwrap()
        );
    }

    #[test]
    fn update_push_blocks_ride_the_signed_catalogue_and_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        // The bundled catalogue may carry a push of its own (catalogue/catalogue.json).
        let bundled = Catalogue::parse(DEFAULT_CATALOGUE_JSON).unwrap();
        assert_eq!(s.releases(), (bundled.engine, bundled.app));
        let with = |engine: serde_json::Value, app: serde_json::Value| {
            let mut value: serde_json::Value =
                serde_json::from_slice(&catalogue_json("2100-01-01T00:00:00Z", 1)).unwrap();
            value["engine"] = engine;
            value["app"] = app;
            let json = serde_json::to_vec(&value).unwrap();
            let (_, sig) = test_sign(&SEED, &json);
            (json, STANDARD.encode(sig))
        };
        for (engine, app) in [
            (json!({"latest": "next"}), json!({"minimumBuild": 1})),
            (
                json!({"latest": "0.1.4", "minimum": "0.1.5"}),
                json!({"minimumBuild": 1}),
            ),
            (
                json!({"latest": "0.1.5", "minimum": "0.1.x"}),
                json!({"minimumBuild": 1}),
            ),
            (json!({"latest": "0.1.5"}), json!({"minimumBuild": 0})),
        ] {
            let (json, sig) = with(engine.clone(), app);
            assert!(s.accept(&json, sig.as_bytes()).is_err(), "{engine}");
        }
        let (json, sig) = with(
            json!({"latest": "0.1.5", "minimum": "0.1.4", "urgent": true}),
            json!({"minimumBuild": 1010}),
        );
        assert!(s.accept(&json, sig.as_bytes()).unwrap());
        let (engine, app) = s.releases();
        let engine = engine.unwrap();
        assert_eq!(
            (
                engine.latest.as_str(),
                engine.minimum.as_deref(),
                engine.urgent
            ),
            ("0.1.5", Some("0.1.4"), true)
        );
        assert_eq!(app.unwrap().minimum_build, 1010);
    }

    #[test]
    fn release_numbers_compare_numerically() {
        use crate::install::catalogue::version_lt;
        assert!(version_lt("0.1.4", "0.1.5"));
        assert!(version_lt("0.1.9", "0.1.10"));
        assert!(version_lt("0.1", "0.1.1"));
        assert!(!version_lt("0.1.0", "0.1"));
        assert!(!version_lt("0.2.0", "0.1.10"));
        assert!(!version_lt("dev", "0.1.0"));
        assert!(!version_lt("0.1.0", ""));
    }

    #[test]
    fn pinned_key_is_valid_or_unset() {
        // Either no key yet (remote off) or a well-formed 32-byte key: a typo must not silently turn it off.
        assert_eq!(pinned_key().is_some(), !PUBLIC_KEY.trim().is_empty());
    }
}
