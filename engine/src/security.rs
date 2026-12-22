//! Computer-local identity and pairing. Secrets never enter logs or device.list.
use crate::cpace;
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt, fs,
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use zeroize::Zeroize;

pub const CODE_TTL: Duration = Duration::from_secs(120);
/// A phone-initiated pairing request (6-digit code shown on the Mac) lives this long.
pub const REQUEST_TTL: Duration = Duration::from_secs(120);
/// CPace exchanges (code guesses) allowed per request before it is destroyed.
pub const REQUEST_ATTEMPTS: u8 = 5;
/// `pair.request` calls allowed per source address per minute.
const REQUESTS_PER_MINUTE: usize = 5;
/// Code guesses (`pair.confirm` exchanges that did not end in a pairing) per source address per minute.
const FAILURES_PER_MINUTE: usize = 10;
/// Code guesses allowed across all addresses in [GLOBAL_WINDOW]; then code pairing pauses until the
/// person resumes it in the Mac window. Per-address limits alone let an attacker who rotates source
/// addresses guess without bound.
pub const GLOBAL_GUESSES: usize = 20;
pub const GLOBAL_WINDOW: Duration = Duration::from_secs(600);
/// Requests waiting on the Mac at once; the oldest is dropped, so a flood cannot bury a real one.
const MAX_PENDING: usize = 4;

/// An error with a stable protocol code (`rate_limited`, `pairing_expired`, ...).
#[derive(Debug)]
pub struct CodedError {
    pub code: &'static str,
    pub message: String,
}
impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CodedError {}
fn coded(code: &'static str, message: &str) -> anyhow::Error {
    CodedError {
        code,
        message: message.into(),
    }
    .into()
}

struct PendingPair {
    id: String,
    device_id: String,
    device_name: String,
    ip: IpAddr,
    code: String,
    expires: Instant,
    /// CPace exchanges started (each one is a single guess at the code).
    attempts: u8,
    /// The engine's half of the latest exchange, kept until the phone's confirmation tag arrives.
    exchange: Option<Exchange>,
}
struct Exchange {
    device_id: String,
    device_name: String,
    responded: cpace::Responded,
}
#[derive(Clone, Serialize, Deserialize)]
struct Device {
    #[serde(rename = "deviceId")]
    id: String,
    #[serde(rename = "deviceName")]
    name: String,
    #[serde(rename = "pairedAt")]
    paired_at: u64,
    token_hash: String,
}
pub struct Security {
    path: PathBuf,
    /// SHA-256 of this engine's DER certificate: the CPace channel identifier for code pairing.
    fingerprint: Option<[u8; 32]>,
    devices: Vec<Device>,
    code: Option<(String, Instant)>,
    pending: Vec<PendingPair>,
    requests: HashMap<IpAddr, Vec<Instant>>,
    failures: HashMap<IpAddr, Vec<Instant>>,
    /// Every code guess from any address, for [GLOBAL_GUESSES].
    guesses: Vec<Instant>,
    /// Set when [GLOBAL_GUESSES] is reached; only the control channel (the Mac window) clears it.
    paused: bool,
    sessions: HashMap<String, String>,
    pub changed: watch::Sender<u64>,
    // Unit fixtures opt in explicitly; production never bypasses authentication.
    #[cfg(test)]
    pub insecure_fixture: bool,
}
/// Sliding one-minute window per source address. `record` adds this attempt; returns false when the
/// address is already at its limit.
fn within_rate(
    log: &mut HashMap<IpAddr, Vec<Instant>>,
    ip: IpAddr,
    now: Instant,
    limit: usize,
    record: bool,
) -> bool {
    if log.len() > 256 {
        log.retain(|_, v| {
            v.iter()
                .any(|t| now.duration_since(*t) < Duration::from_secs(60))
        });
    }
    let entry = log.entry(ip).or_default();
    entry.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
    if record {
        entry.push(now);
        entry.len() <= limit
    } else {
        entry.len() < limit
    }
}
/// Uniform 000000-999999 from the OS random source (rejection sampling, no modulo bias).
fn six_digits() -> String {
    loop {
        let bytes = *uuid::Uuid::new_v4().as_bytes();
        let n = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}
pub fn secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
pub fn hash(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value.as_ref()))
}
/// Owner-only file modes. Windows has no mode bits: the files live in the user's own profile folder, whose
/// default ACL already admits only that user, SYSTEM and administrators.
fn private_options(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(not(unix))]
    {
        options
    }
}
fn make_private(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}
pub fn private_write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        let mut file = private_options(options.write(true).create_new(true)).open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        // Windows `rename` replaces an existing file too (std uses MoveFileEx with replace).
        fs::rename(&tmp, path)?;
        make_private(path, 0o600)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
/// The file's bytes, or `None` only when it certainly does not exist. Any other failure is an error:
/// `Path::exists` answers `false` for a file it may not read, and the caller would then replace a
/// good identity or device list with a new one, which unpairs every phone.
fn read_existing(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {} (not replaced)", path.display())),
    }
}
impl Security {
    fn fixture_auth(&self) -> bool {
        #[cfg(test)]
        {
            self.insecure_fixture
        }
        #[cfg(not(test))]
        {
            false
        }
    }
    pub fn load(base: &Path) -> Result<Self> {
        fs::create_dir_all(base)?;
        make_private(base, 0o700)?;
        let path = base.join("devices.json");
        let devices = match read_existing(&path)? {
            Some(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid {} (not overwritten)", path.display()))?,
            None => Vec::new(),
        };
        Ok(Self {
            path,
            fingerprint: None,
            devices,
            code: None,
            pending: Vec::new(),
            requests: HashMap::new(),
            failures: HashMap::new(),
            guesses: Vec::new(),
            paused: false,
            sessions: HashMap::new(),
            changed: watch::channel(0).0,
            #[cfg(test)]
            insecure_fixture: false,
        })
    }
    pub fn audit(&self, event: &str) {
        // Events contain no caller-provided text or credentials.
        let line = format!(
            "{} {event}\n",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );
        let mut options = fs::OpenOptions::new();
        if let Ok(mut f) = private_options(options.append(true).create(true))
            .open(self.path.with_file_name("security.log"))
        {
            let _ = f.write_all(line.as_bytes());
        }
        eprintln!("Security: {event}");
    }
    pub fn pair(&mut self) -> String {
        let code = secret();
        self.code = Some((hash(&code), Instant::now() + CODE_TTL));
        self.audit("pair.created");
        code
    }
    pub fn claim(&mut self, params: &Value) -> Result<Value> {
        // No attempt limiter: codes are 244-bit and expire, so guessing is hopeless, while a global
        // limiter let any LAN host lock the user out of pairing with five bad claims.
        let now = Instant::now();
        let supplied = params["code"].as_str().unwrap_or("");
        if !self
            .code
            .as_ref()
            .is_some_and(|(code, expiry)| *expiry > now && hash(supplied) == *code)
        {
            self.audit("claim.refused");
            bail!("invalid or expired pairing code");
        }
        let id = params["deviceId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .context("deviceId required (1..128 bytes)")?;
        let name = params["deviceName"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .context("deviceName required (1..128 bytes)")?;
        let result = self.register_device(id, name)?;
        self.code = None;
        self.audit("claim.accepted");
        Ok(result)
    }
    /// Stores a device and returns its new token. A valid one-time code or confirmed request is proof
    /// of physical access to the Mac, so it replaces an earlier pairing of the same device (the
    /// phone's "Forget" only deletes its own token).
    fn register_device(&mut self, id: &str, name: &str) -> Result<Value> {
        let replaced = self.devices.iter().any(|d| d.id == id);
        let token = secret();
        let mut devices: Vec<Device> = self
            .devices
            .iter()
            .filter(|d| d.id != id)
            .cloned()
            .collect();
        devices.push(Device {
            id: id.into(),
            name: name.into(),
            paired_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            token_hash: hash(&token),
        });
        private_write(&self.path, &serde_json::to_vec(&devices)?)?;
        self.devices = devices;
        if replaced {
            // Close any live session still using the old token.
            self.sessions.retain(|_, d| d != id);
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
        Ok(json!({"token":token,"deviceId":id}))
    }
    /// A phone that found this Mac over Bonjour asks to pair. The Mac shows a 6-digit code (settings
    /// window / control socket only); the person types it on the phone, which proves it knows it with
    /// CPace in `pair.confirm` / `pair.finish`. The code never travels over the network.
    pub fn request_pair(&mut self, ip: IpAddr, params: &Value) -> Result<Value> {
        let name: String = params["deviceName"]
            .as_str()
            .context("deviceName required (1..128 bytes)")?
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if name.is_empty() || name.len() > 128 {
            bail!("deviceName required (1..128 bytes)");
        }
        let device_id = params["deviceId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .unwrap_or("")
            .to_owned();
        self.check_paused()?;
        let now = Instant::now();
        if !within_rate(&mut self.requests, ip, now, REQUESTS_PER_MINUTE, true) {
            self.audit("pair.request.rate_limited");
            return Err(coded(
                "rate_limited",
                "too many pairing requests; wait a minute",
            ));
        }
        self.prune_pending(now);
        // One request per phone: a retry replaces the earlier code instead of stacking up.
        self.pending
            .retain(|p| !(p.ip == ip && (device_id.is_empty() || p.device_id == device_id)));
        while self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        let request = PendingPair {
            id: secret(),
            device_id,
            device_name: name,
            ip,
            code: six_digits(),
            expires: now + REQUEST_TTL,
            attempts: 0,
            exchange: None,
        };
        let id = request.id.clone();
        self.pending.push(request);
        self.audit("pair.requested");
        Ok(json!({"requestId":id,"expiresIn":REQUEST_TTL.as_secs(),"digits":6}))
    }
    /// The engine's certificate fingerprint (lowercase hex SHA-256 of the DER leaf), bound into every
    /// confirmation-code exchange.
    pub fn set_fingerprint(&mut self, hex_digest: &str) -> Result<()> {
        let bytes = hex::decode(hex_digest).context("fingerprint is not hex")?;
        self.fingerprint = Some(
            bytes
                .try_into()
                .ok()
                .context("fingerprint is not 32 bytes")?,
        );
        Ok(())
    }
    /// Step 1 of binding the code to the certificate: the phone's CPace share `ya`. The engine answers
    /// with its share and its key-confirmation tag; nothing secret is released yet. The code itself never
    /// travels: each call is exactly one guess, so it counts against the request's five attempts and
    /// the address's wrong-code limit before anyone knows whether it was right.
    pub fn confirm_pair(&mut self, ip: IpAddr, params: &Value) -> Result<Value> {
        self.check_paused()?;
        let now = Instant::now();
        if !within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, false) {
            self.audit("pair.confirm.rate_limited");
            return Err(coded("rate_limited", "too many wrong codes; wait a minute"));
        }
        self.prune_pending(now);
        let Some(fingerprint) = self.fingerprint else {
            bail!("code pairing is not available: no certificate");
        };
        if params.get("code").is_some() {
            // An app that sends the code in clear may be talking to a relay, which now knows it: the
            // request must not outlive this message.
            if let Some(id) = params["requestId"].as_str() {
                self.cancel_pair(id);
            }
            self.audit("pair.confirm.refused");
            return Err(coded(
                "invalid_request",
                "pair.confirm needs a cpace.ya share; update the DuoDeck app",
            ));
        }
        let Some(ya) = params["cpace"]["ya"]
            .as_str()
            .and_then(|s| B64.decode(s).ok())
        else {
            return Err(coded(
                "invalid_request",
                "pair.confirm needs a cpace.ya share; update the DuoDeck app",
            ));
        };
        let index = self.find_pending(ip, params, now)?;
        if self.pending[index].attempts >= REQUEST_ATTEMPTS {
            self.pending.remove(index);
            return Err(coded(
                "pairing_expired",
                "too many wrong codes; ask to pair again",
            ));
        }
        let device = params["deviceId"].as_str().unwrap_or("").to_owned();
        self.count_guess(ip, now);
        let request = &mut self.pending[index];
        request.attempts += 1;
        let sid = request.id.clone().into_bytes();
        let ci = cpace::pairing_ci(&fingerprint, &device);
        // ADa: the name exactly as the phone sent it, so it is authenticated by the exchange.
        let ada = params["deviceName"].as_str().unwrap_or("").as_bytes();
        let mut yb = cpace::sample_scalar();
        let responded = cpace::respond(request.code.as_bytes(), &ci, &sid, &ya, ada, &yb);
        yb.zeroize();
        let Some(responded) = responded else {
            request.exchange = None;
            self.audit("pair.confirm.refused");
            return Err(coded("invalid_request", "invalid cpace share"));
        };
        let reply =
            json!({"cpace":{"yb":B64.encode(responded.yb),"tag":B64.encode(responded.tag_b)}});
        let name = params["deviceName"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .unwrap_or(&request.device_name)
            .to_owned();
        request.exchange = Some(Exchange {
            device_id: device,
            device_name: name,
            responded,
        });
        self.audit("pair.confirm.started");
        Ok(reply)
    }
    /// Step 2: the phone's key-confirmation tag. It verifies only if the phone used the code shown on
    /// this Mac and saw this engine's certificate; then, and only then, the long-lived token is issued,
    /// sealed under a key from the exchange.
    pub fn finish_pair(&mut self, ip: IpAddr, params: &Value) -> Result<Value> {
        self.check_paused()?;
        let now = Instant::now();
        if !within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, false) {
            self.audit("pair.confirm.rate_limited");
            return Err(coded("rate_limited", "too many wrong codes; wait a minute"));
        }
        self.prune_pending(now);
        let tag = params["cpace"]["tag"]
            .as_str()
            .and_then(|s| B64.decode(s).ok())
            .unwrap_or_default();
        let index = self.find_pending(ip, params, now)?;
        let device = params["deviceId"].as_str().unwrap_or("");
        // One tag per exchange: a wrong one burns it, and the attempt was already counted.
        let verified = match self.pending[index].exchange.take() {
            Some(e) if e.device_id == device && e.responded.verify_a(&tag) => e,
            _ => {
                self.count_guess(ip, now);
                self.audit("pair.confirm.refused");
                if self.pending[index].attempts >= REQUEST_ATTEMPTS {
                    self.pending.remove(index);
                    return Err(coded(
                        "pairing_expired",
                        "too many wrong codes; ask to pair again",
                    ));
                }
                return Err(coded("wrong_code", "wrong code"));
            }
        };
        let result = self.register_device(&verified.device_id, &verified.device_name)?;
        let token = result["token"].as_str().unwrap_or_default();
        let sealed = verified
            .responded
            .keys
            .seal(verified.device_id.as_bytes(), token.as_bytes());
        self.pending.remove(index);
        // The guess this exchange was counted as turned out right: give it back.
        if let Some(log) = self.failures.get_mut(&ip) {
            log.pop();
        }
        self.guesses.pop();
        self.audit("pair.confirm.accepted");
        Ok(json!({"deviceId":verified.device_id,"cpace":{"token":B64.encode(sealed)}}))
    }
    /// The pending request a `pair.confirm` / `pair.finish` refers to, checked against the device.
    fn find_pending(&mut self, ip: IpAddr, params: &Value, now: Instant) -> Result<usize> {
        let device = params["deviceId"].as_str().unwrap_or("");
        if device.is_empty() || device.len() > 128 {
            return Err(coded("invalid_request", "deviceId required (1..128 bytes)"));
        }
        let Some(index) = params["requestId"]
            .as_str()
            .and_then(|id| self.pending.iter().position(|p| p.id == id))
        else {
            self.count_guess(ip, now);
            self.audit("pair.confirm.refused");
            return Err(coded(
                "pairing_expired",
                "no pending pairing request; ask to pair again",
            ));
        };
        let request = &self.pending[index];
        if !request.device_id.is_empty() && request.device_id != device {
            self.count_guess(ip, now);
            self.audit("pair.confirm.refused");
            bail!("this request belongs to another device");
        }
        Ok(index)
    }
    /// One code guess (or a refused confirm): counts per address and globally. Reaching
    /// [GLOBAL_GUESSES] pauses code pairing; the exchange in progress still finishes.
    fn count_guess(&mut self, ip: IpAddr, now: Instant) {
        within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, true);
        self.guesses
            .retain(|t| now.duration_since(*t) < GLOBAL_WINDOW);
        self.guesses.push(now);
        if self.guesses.len() >= GLOBAL_GUESSES && !self.paused {
            self.paused = true;
            self.audit("pair.code.paused");
        }
    }
    fn check_paused(&mut self) -> Result<()> {
        if self.paused {
            self.pending.clear();
            return Err(coded(
                "pairing_paused",
                "pairing by code is paused after too many wrong codes; resume it in DuoDeck on the Mac",
            ));
        }
        Ok(())
    }
    pub fn code_pairing_paused(&self) -> bool {
        self.paused
    }
    /// The person resumed code pairing in the Mac window (control channel only).
    pub fn resume_code_pairing(&mut self) {
        if self.paused {
            self.audit("pair.code.resumed");
        }
        self.paused = false;
        self.guesses.clear();
    }
    pub fn cancel_pair(&mut self, request_id: &str) -> bool {
        let before = self.pending.len();
        self.pending.retain(|p| p.id != request_id);
        self.pending.len() != before
    }
    fn prune_pending(&mut self, now: Instant) {
        self.pending.retain(|p| p.expires > now);
    }
    /// What the settings window shows: who is asking and the code to read out. Control socket only.
    pub fn pending_list(&mut self) -> Value {
        let now = Instant::now();
        self.prune_pending(now);
        if self.paused {
            self.pending.clear();
        }
        json!(
            self.pending
                .iter()
                .map(|p| json!({
                    "requestId": p.id,
                    "deviceName": p.device_name,
                    "code": p.code,
                    "address": p.ip.to_string(),
                    "expiresIn": p.expires.saturating_duration_since(now).as_secs(),
                }))
                .collect::<Vec<_>>()
        )
    }
    pub fn authenticate(&mut self, session: &str, device: &str, token: &str) -> Result<()> {
        if !self.fixture_auth()
            && !self
                .devices
                .iter()
                .any(|d| d.id == device && d.token_hash == hash(token))
        {
            bail!("unpaired or revoked device");
        }
        self.sessions.insert(session.into(), device.into());
        Ok(())
    }
    pub fn active(&self, session: &str) -> bool {
        self.fixture_auth() || self.sessions.contains_key(session)
    }
    pub fn disconnect(&mut self, session: &str) {
        self.sessions.remove(session);
    }
    pub fn list(&self) -> Value {
        json!({"devices":self.devices.iter().map(|d| json!({"deviceId":d.id,"deviceName":d.name,"pairedAt":d.paired_at})).collect::<Vec<_>>()})
    }
    pub fn revoke(&mut self, device: &str) -> Result<()> {
        let devices: Vec<_> = self
            .devices
            .iter()
            .filter(|d| d.id != device)
            .cloned()
            .collect();
        if devices.len() == self.devices.len() {
            bail!("unknown device");
        }
        private_write(&self.path, &serde_json::to_vec(&devices)?)?;
        self.devices = devices;
        self.sessions.retain(|_, id| id != device);
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        self.audit("device.revoked");
        Ok(())
    }
}

/// This engine's certificate and key. Created once, then loaded for good: phones pin its fingerprint, so an
/// identity that exists but cannot be read or parsed stops the engine instead of being replaced.
pub async fn certificate(base: &Path) -> Result<(axum_server::tls_rustls::RustlsConfig, String)> {
    let path = base.join("identity.json");
    // One atomic file means a crash cannot leave a mismatched key/certificate pair.
    let identity: Value = if let Some(bytes) = read_existing(&path)? {
        serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid {} (not replaced)", path.display()))?
    } else {
        eprintln!(
            "Identity: none at {}; creating one. Phones paired before must pair again.",
            path.display()
        );
        let key = rcgen::KeyPair::generate()?;
        let cert = rcgen::CertificateParams::new(vec!["localhost".into(), "duodeck.local".into()])?
            .self_signed(&key)?;
        let value =
            json!({"cert":cert.pem(),"key":key.serialize_pem(),"fingerprint":hash(cert.der())});
        private_write(&path, &serde_json::to_vec(&value)?)?;
        value
    };
    let cert = identity["cert"]
        .as_str()
        .context("invalid identity certificate")?;
    let key = identity["key"].as_str().context("invalid identity key")?;
    // Recompute from stored certificate rather than trusting metadata.
    let der = rustls_pemfile::certs(&mut cert.as_bytes())
        .next()
        .context("missing certificate")??;
    let fingerprint = hash(der);
    let config = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert.as_bytes().to_vec(),
        key.as_bytes().to_vec(),
    )
    .await?;
    Ok((config, fingerprint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpace::tests::Initiator;
    #[tokio::test]
    async fn the_identity_is_created_once_and_then_loaded() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, first) = certificate(tmp.path()).await.unwrap();
        let path = tmp.path().join("identity.json");
        let stored = fs::read(&path).unwrap();
        // Every engine start (so every update) after the first one.
        for _ in 0..2 {
            let (_, again) = certificate(tmp.path()).await.unwrap();
            assert_eq!(again, first);
        }
        assert_eq!(fs::read(&path).unwrap(), stored);
    }
    /// The file format of 0.1.0 to 0.1.5, written here by hand: those installs keep their identity.
    #[tokio::test]
    async fn an_identity_from_an_earlier_version_keeps_its_fingerprint() {
        let tmp = tempfile::tempdir().unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".into(), "duodeck.local".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let old =
            json!({"cert":cert.pem(),"key":key.serialize_pem(),"fingerprint":hash(cert.der())});
        fs::write(tmp.path().join("identity.json"), old.to_string()).unwrap();
        let (_, fingerprint) = certificate(tmp.path()).await.unwrap();
        assert_eq!(fingerprint, hash(cert.der()));
    }
    #[tokio::test]
    async fn an_unreadable_or_damaged_identity_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("identity.json");
        fs::write(&path, "{ damaged").unwrap();
        assert!(certificate(tmp.path()).await.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ damaged");
        // A directory fails to read with something other than NotFound, for root too (CI).
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(certificate(tmp.path()).await.is_err());
        assert!(path.is_dir());
    }
    #[test]
    fn an_unreadable_or_damaged_device_list_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("devices.json");
        fs::write(&path, "[ damaged").unwrap();
        assert!(Security::load(tmp.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[ damaged");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(Security::load(tmp.path()).is_err());
        assert!(path.is_dir());
    }
    #[test]
    fn claim_expiry_single_use_hash_restart_and_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
        let code = s.pair();
        let p = json!({"code":code,"deviceId":"phone","deviceName":"Phone"});
        assert!(s.claim(&json!({"code":"wrong"})).is_err());
        s.code.as_mut().unwrap().1 = Instant::now() - Duration::from_secs(1);
        assert!(s.claim(&p).is_err());
        let p = json!({"code":s.pair(),"deviceId":"phone","deviceName":"Phone"});
        let result = s.claim(&p).unwrap();
        let token = result["token"].as_str().unwrap();
        assert!(s.claim(&p).is_err());
        assert!(!fs::read_to_string(&s.path).unwrap().contains(token));
        let mut s = Security::load(tmp.path()).unwrap();
        assert!(s.authenticate("bad", "phone", "wrong").is_err());
        s.authenticate("session", "phone", token).unwrap();
        assert!(s.active("session"));
        s.revoke("phone").unwrap();
        assert!(!s.active("session"));
        assert!(s.authenticate("again", "phone", token).is_err());
    }
    #[test]
    fn a_valid_code_replaces_an_existing_pairing_of_the_same_device() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
        let code = s.pair();
        let first = s
            .claim(&json!({"code":code,"deviceId":"p","deviceName":"P"}))
            .unwrap();
        let old = first["token"].as_str().unwrap().to_owned();
        s.authenticate("live", "p", &old).unwrap();
        let code = s.pair();
        let again = s
            .claim(&json!({"code":code,"deviceId":"p","deviceName":"P"}))
            .unwrap();
        let new = again["token"].as_str().unwrap();
        assert_eq!(s.devices.len(), 1);
        assert!(!s.active("live"));
        assert!(s.authenticate("x", "p", &old).is_err());
        s.authenticate("y", "p", new).unwrap();
        // Wrong codes never replace anything, and there is no lockout.
        for _ in 0..10 {
            assert!(
                s.claim(&json!({"code":"wrong","deviceId":"p","deviceName":"P"}))
                    .is_err()
            );
        }
        let code = s.pair();
        s.claim(&json!({"code":code,"deviceId":"q","deviceName":"Q"}))
            .unwrap();
    }
    fn lan(n: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, n])
    }
    const OWN: [u8; 32] = [0xab; 32];
    /// A security store that knows its certificate, as the running engine does.
    fn secured(dir: &Path) -> Security {
        let mut s = Security::load(dir).unwrap();
        s.set_fingerprint(&hex::encode(OWN)).unwrap();
        s
    }
    fn code_of(s: &mut Security, request: &str) -> String {
        s.pending_list()
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["requestId"] == request)
            .unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn ask(s: &mut Security, ip: IpAddr, device: &str) -> String {
        s.request_pair(ip, &json!({"deviceName":"Phone","deviceId":device}))
            .unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn error_code(e: anyhow::Error) -> String {
        e.downcast_ref::<CodedError>()
            .map(|c| c.code.to_owned())
            .unwrap_or_else(|| e.to_string())
    }
    /// The phone's side of code pairing: CPace with `code` over the certificate it `saw`. Ok(token), the
    /// engine's error code, or "phone_rejected" when the engine's tag does not verify (wrong code or a
    /// different certificate), in which case the phone sends nothing more.
    fn phone_pairs(
        s: &mut Security,
        ip: IpAddr,
        request: &str,
        device: &str,
        code: &str,
        saw: &[u8; 32],
    ) -> Result<String, String> {
        let a = Initiator::start(
            code.as_bytes(),
            &cpace::pairing_ci(saw, device),
            request.as_bytes(),
            "Alex’s iPhone".as_bytes(),
            cpace::sample_scalar(),
        );
        let reply = s
            .confirm_pair(ip, &json!({"requestId":request,"deviceId":device,"deviceName":"Alex’s iPhone","cpace":{"ya":B64.encode(a.ya)}}))
            .map_err(error_code)?;
        let yb = B64.decode(reply["cpace"]["yb"].as_str().unwrap()).unwrap();
        let tag = B64.decode(reply["cpace"]["tag"].as_str().unwrap()).unwrap();
        let Some(keys) = a.finish(&yb, &tag) else {
            return Err("phone_rejected".into());
        };
        let done = s
            .finish_pair(ip, &json!({"requestId":request,"deviceId":device,"cpace":{"tag":B64.encode(a.tag(&keys))}}))
            .map_err(error_code)?;
        assert_eq!(done["deviceId"], device);
        assert!(done.get("token").is_none(), "the token only travels sealed");
        let sealed = B64
            .decode(done["cpace"]["token"].as_str().unwrap())
            .unwrap();
        Ok(String::from_utf8(keys.open(device.as_bytes(), &sealed).unwrap()).unwrap())
    }
    #[test]
    fn a_phone_request_is_confirmed_with_the_code_shown_on_the_mac() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = secured(tmp.path());
        let asked = s
            .request_pair(
                lan(5),
                &json!({"deviceName":"Alex’s iPhone","deviceId":"duo"}),
            )
            .unwrap();
        assert_eq!(asked["expiresIn"], 120);
        // The requester never learns the code; the settings window does.
        assert!(asked.get("code").is_none());
        let id = asked["requestId"].as_str().unwrap();
        let code = code_of(&mut s, id);
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        let pending = s.pending_list();
        assert_eq!(pending[0]["deviceName"], "Alex’s iPhone");
        assert_eq!(pending[0]["address"], "192.168.1.5");
        // Another device cannot use the request, even from the same address.
        assert!(phone_pairs(&mut s, lan(5), id, "other", &code, &OWN).is_err());
        // The bare code is no longer accepted: only a CPace share binds it to the certificate.
        let bare = s
            .confirm_pair(
                lan(5),
                &json!({"requestId":id,"code":code,"deviceId":"duo"}),
            )
            .unwrap_err();
        assert_eq!(error_code(bare), "invalid_request");
        // A code sent in clear may have reached a relay: that request is gone, even for CPace.
        assert_eq!(
            phone_pairs(&mut s, lan(5), id, "duo", &code, &OWN).unwrap_err(),
            "pairing_expired"
        );
        let id = &ask(&mut s, lan(5), "duo");
        let code = code_of(&mut s, id);
        let token = phone_pairs(&mut s, lan(5), id, "duo", &code, &OWN).unwrap();
        s.authenticate("session", "duo", &token).unwrap();
        assert_eq!(s.devices[0].name, "Alex’s iPhone");
        assert_eq!(s.pending_list().as_array().unwrap().len(), 0);
        // Single use.
        assert_eq!(
            phone_pairs(&mut s, lan(5), id, "duo", &code, &OWN).unwrap_err(),
            "pairing_expired"
        );
        // Only the hash of the token reaches disk.
        assert!(!fs::read_to_string(&s.path).unwrap().contains(&token));
        // QR pairing keeps working next to it.
        let qr = s.pair();
        s.claim(&json!({"code":qr,"deviceId":"q","deviceName":"Q"}))
            .unwrap();
        assert_eq!(s.devices.len(), 2);
    }
    #[test]
    fn requests_expire_and_wrong_codes_burn_the_request() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = secured(tmp.path());
        let id = ask(&mut s, lan(1), "p");
        let code = code_of(&mut s, &id);
        let wrong = if code == "000000" { "111111" } else { "000000" };
        // A wrong code fails on the phone (the engine's tag does not verify) and still uses an attempt.
        for n in 1..=REQUEST_ATTEMPTS {
            assert_eq!(
                phone_pairs(&mut s, lan(1), &id, "p", wrong, &OWN).unwrap_err(),
                "phone_rejected",
                "attempt {n}"
            );
        }
        // Five exchanges are spent: even the right code no longer works.
        assert_eq!(
            phone_pairs(&mut s, lan(1), &id, "p", &code, &OWN).unwrap_err(),
            "pairing_expired"
        );
        assert!(s.devices.is_empty());
        // A tag without an exchange, or a forged one, is refused and issues nothing.
        let id = ask(&mut s, lan(2), "p");
        let forged = json!({"requestId":id,"deviceId":"p","cpace":{"tag":B64.encode([7u8; 64])}});
        assert_eq!(
            error_code(s.finish_pair(lan(2), &forged).unwrap_err()),
            "wrong_code"
        );
        // An invalid share (the neutral element) aborts the exchange.
        let neutral = json!({"requestId":id,"deviceId":"p","cpace":{"ya":B64.encode([0u8; 32])}});
        assert_eq!(
            error_code(s.confirm_pair(lan(2), &neutral).unwrap_err()),
            "invalid_request"
        );
        // Expiry.
        let id = ask(&mut s, lan(3), "p");
        let code = code_of(&mut s, &id);
        s.pending
            .iter_mut()
            .for_each(|p| p.expires = Instant::now() - Duration::from_secs(1));
        assert_eq!(
            phone_pairs(&mut s, lan(3), &id, "p", &code, &OWN).unwrap_err(),
            "pairing_expired"
        );
        assert_eq!(s.pending_list().as_array().unwrap().len(), 0);
        assert!(s.devices.is_empty());
    }
    /// A machine in the middle terminates TLS with its own certificate and relays the exchange to the
    /// real engine. The phone binds the certificate it saw, the engine its own, so the tags never verify,
    /// nothing is issued, and the relay learns nothing it can test codes against offline: every value it
    /// carried (Ya, Yb, the engine's tag) depends on a secret scalar it never sees.
    #[test]
    fn a_relay_with_another_certificate_gets_no_token() {
        let tmp = tempfile::tempdir().unwrap();
        let mut engine = secured(tmp.path());
        let relay_cert = [0x11; 32];
        let id = ask(&mut engine, lan(7), "duo");
        let code = code_of(&mut engine, &id);
        // Passive relay: the person types the right code, but the phone saw the relay's certificate.
        assert_eq!(
            phone_pairs(&mut engine, lan(7), &id, "duo", &code, &relay_cert).unwrap_err(),
            "phone_rejected"
        );
        // The relay now holds the phone's share and the engine's reply. Replaying the phone's share
        // and inventing a tag for it gets nothing; the exchange is burned after one tag.
        let phone = Initiator::start(
            code.as_bytes(),
            &cpace::pairing_ci(&relay_cert, "duo"),
            id.as_bytes(),
            b"",
            cpace::sample_scalar(),
        );
        let reply = engine
            .confirm_pair(
                lan(7),
                &json!({"requestId":id,"deviceId":"duo","cpace":{"ya":B64.encode(phone.ya)}}),
            )
            .unwrap();
        let yb = B64.decode(reply["cpace"]["yb"].as_str().unwrap()).unwrap();
        let tag_b = B64.decode(reply["cpace"]["tag"].as_str().unwrap()).unwrap();
        assert!(
            phone.finish(&yb, &tag_b).is_none(),
            "the phone refuses the engine's tag"
        );
        // Even with the code in hand, keys computed over the relay's certificate do not verify.
        for forged in [vec![0u8; 64], tag_b.clone()] {
            let e = engine
                .finish_pair(
                    lan(7),
                    &json!({"requestId":id,"deviceId":"duo","cpace":{"tag":B64.encode(&forged)}}),
                )
                .unwrap_err();
            assert_eq!(error_code(e), "wrong_code");
        }
        assert!(engine.devices.is_empty());
        // Active relay: it runs CPace itself with the engine's certificate, but without the code each
        // run is one online guess, and five burn the request.
        let id = ask(&mut engine, lan(8), "duo");
        let code = code_of(&mut engine, &id);
        let mut outcomes = Vec::new();
        for guess in 0..REQUEST_ATTEMPTS + 1 {
            let guess = format!(
                "{:06}",
                (guess as u32 + 1 + code.parse::<u32>().unwrap()) % 1_000_000
            );
            outcomes.push(phone_pairs(&mut engine, lan(8), &id, "duo", &guess, &OWN).unwrap_err());
        }
        assert_eq!(
            outcomes.iter().filter(|o| *o == "phone_rejected").count(),
            5
        );
        assert_eq!(outcomes.last().unwrap(), "pairing_expired");
        assert!(engine.devices.is_empty());
        // The real phone, on the engine's own certificate, pairs on a fresh request.
        let id = ask(&mut engine, lan(9), "duo");
        let code = code_of(&mut engine, &id);
        assert!(phone_pairs(&mut engine, lan(9), &id, "duo", &code, &OWN).is_ok());
    }
    /// Per-address limits alone let an attacker who rotates addresses guess without bound: after
    /// GLOBAL_GUESSES wrong guesses from anywhere, code pairing stops until the person resumes it.
    #[test]
    fn guesses_from_many_addresses_pause_code_pairing_until_the_mac_resumes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = secured(tmp.path());
        // A right pairing is not a wrong guess: it gives its count back.
        let id = ask(&mut s, lan(200), "mine");
        let code = code_of(&mut s, &id);
        phone_pairs(&mut s, lan(200), &id, "mine", &code, &OWN).unwrap();
        let mut guessed = 0;
        'attack: for n in 1..=GLOBAL_GUESSES as u8 {
            let id = ask(&mut s, lan(n), &format!("p{n}"));
            let code = code_of(&mut s, &id);
            let wrong = if code == "000000" { "111111" } else { "000000" };
            for _ in 0..2 {
                assert_eq!(
                    phone_pairs(&mut s, lan(n), &id, &format!("p{n}"), wrong, &OWN).unwrap_err(),
                    "phone_rejected"
                );
                guessed += 1;
                if guessed == GLOBAL_GUESSES {
                    break 'attack;
                }
            }
        }
        assert!(s.code_pairing_paused());
        // Nothing code-related works from any address, the Mac shows no codes, QR pairing still works.
        let e = s
            .request_pair(lan(250), &json!({"deviceName":"Mine","deviceId":"mine"}))
            .unwrap_err();
        assert_eq!(error_code(e), "pairing_paused");
        assert_eq!(s.pending_list().as_array().unwrap().len(), 0);
        let late = json!({"requestId":"x","deviceId":"p1","cpace":{"ya":B64.encode([1u8; 32])}});
        assert_eq!(
            error_code(s.confirm_pair(lan(1), &late).unwrap_err()),
            "pairing_paused"
        );
        assert_eq!(
            error_code(s.finish_pair(lan(1), &late).unwrap_err()),
            "pairing_paused"
        );
        let qr = s.pair();
        s.claim(&json!({"code":qr,"deviceId":"q","deviceName":"Q"}))
            .unwrap();
        // The person resumes it in the Mac window; their phone pairs.
        s.resume_code_pairing();
        assert!(!s.code_pairing_paused());
        let id = ask(&mut s, lan(250), "mine");
        let code = code_of(&mut s, &id);
        phone_pairs(&mut s, lan(250), &id, "mine", &code, &OWN).unwrap();
    }
    #[test]
    fn requests_and_wrong_codes_are_rate_limited_per_address() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = secured(tmp.path());
        for _ in 0..REQUESTS_PER_MINUTE {
            s.request_pair(lan(9), &json!({"deviceName":"P"})).unwrap();
        }
        let e = s
            .request_pair(lan(9), &json!({"deviceName":"P"}))
            .unwrap_err();
        assert_eq!(e.downcast_ref::<CodedError>().unwrap().code, "rate_limited");
        // Another address is unaffected: a flood from one phone cannot block the user's.
        s.request_pair(lan(10), &json!({"deviceName":"Mine"}))
            .unwrap();
        // Guessing across many requests from one address is capped too.
        let mut s = secured(tmp.path());
        let mut refused = 0;
        let attacker = lan(99);
        for _ in 0..3 {
            let id = ask(&mut s, attacker, "p");
            for _ in 0..REQUEST_ATTEMPTS {
                match phone_pairs(&mut s, attacker, &id, "p", "abcdef", &OWN) {
                    Err(e) if e == "rate_limited" => refused += 1,
                    Err(_) => {}
                    Ok(_) => panic!("must not pair"),
                }
            }
        }
        assert!(refused > 0, "wrong codes must hit the per-address cap");
    }
    #[test]
    fn a_retry_replaces_the_old_request_and_the_queue_is_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
        let first = s
            .request_pair(lan(3), &json!({"deviceName":"P","deviceId":"p"}))
            .unwrap();
        let second = s
            .request_pair(lan(3), &json!({"deviceName":"P","deviceId":"p"}))
            .unwrap();
        assert_ne!(first["requestId"], second["requestId"]);
        assert_eq!(s.pending_list().as_array().unwrap().len(), 1);
        for n in 10..20 {
            let _ = s.request_pair(
                lan(n),
                &json!({"deviceName":"Other","deviceId":format!("d{n}")}),
            );
        }
        assert!(s.pending_list().as_array().unwrap().len() <= MAX_PENDING);
        let id = s.pending_list()[0]["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(s.cancel_pair(&id));
        assert!(!s.cancel_pair(&id));
        // Control characters are stripped from the name shown on the Mac.
        let named = s
            .request_pair(lan(4), &json!({"deviceName":"A\nB\u{7}"}))
            .unwrap();
        let shown = s.pending_list();
        let row = shown
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["requestId"] == named["requestId"])
            .unwrap();
        assert_eq!(row["deviceName"], "AB");
        assert!(s.request_pair(lan(4), &json!({"deviceName":""})).is_err());
    }
    #[tokio::test]
    async fn identity_is_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, first) = certificate(tmp.path()).await.unwrap();
        let (_, next) = certificate(tmp.path()).await.unwrap();
        assert_eq!(first, next);
    }
}
