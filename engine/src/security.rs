//! Computer-local identity and pairing. Secrets never enter logs or device.list.
use anyhow::{Context, Result, bail};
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

pub const CODE_TTL: Duration = Duration::from_secs(120);
/// A phone-initiated pairing request (6-digit code shown on the Mac) lives this long.
pub const REQUEST_TTL: Duration = Duration::from_secs(120);
/// Wrong codes allowed per request before it is destroyed.
pub const REQUEST_ATTEMPTS: u8 = 5;
/// `pair.request` calls allowed per source address per minute.
const REQUESTS_PER_MINUTE: usize = 5;
/// Wrong `pair.confirm` codes allowed per source address per minute (across requests).
const FAILURES_PER_MINUTE: usize = 10;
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
    attempts: u8,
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
    devices: Vec<Device>,
    code: Option<(String, Instant)>,
    pending: Vec<PendingPair>,
    requests: HashMap<IpAddr, Vec<Instant>>,
    failures: HashMap<IpAddr, Vec<Instant>>,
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
pub fn private_write(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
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
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(base)?;
        fs::set_permissions(base, fs::Permissions::from_mode(0o700))?;
        let path = base.join("devices.json");
        let devices = if path.exists() {
            serde_json::from_slice(&fs::read(&path)?)?
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            devices,
            code: None,
            pending: Vec::new(),
            requests: HashMap::new(),
            failures: HashMap::new(),
            sessions: HashMap::new(),
            changed: watch::channel(0).0,
            #[cfg(test)]
            insecure_fixture: false,
        })
    }
    pub fn audit(&self, event: &str) {
        use std::os::unix::fs::OpenOptionsExt;
        // Events contain no caller-provided text or credentials.
        let line = format!(
            "{} {event}\n",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );
        if let Ok(mut f) = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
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
    /// window / control socket only); the person types it on the phone and the phone sends it back in
    /// `pair.confirm`. The code never travels to the requester.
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
        };
        let id = request.id.clone();
        self.pending.push(request);
        self.audit("pair.requested");
        Ok(json!({"requestId":id,"expiresIn":REQUEST_TTL.as_secs(),"digits":6}))
    }
    /// The phone sends back the code the person read off the Mac.
    pub fn confirm_pair(&mut self, ip: IpAddr, params: &Value) -> Result<Value> {
        let now = Instant::now();
        if !within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, false) {
            self.audit("pair.confirm.rate_limited");
            return Err(coded("rate_limited", "too many wrong codes; wait a minute"));
        }
        self.prune_pending(now);
        let supplied = params["code"].as_str().unwrap_or("");
        let request_id = params["requestId"].as_str();
        let device = params["deviceId"].as_str().unwrap_or("");
        let Some(index) = self.pending.iter().position(|p| match request_id {
            Some(id) => p.id == id,
            None => p.ip == ip && p.device_id == device,
        }) else {
            within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, true);
            self.audit("pair.confirm.refused");
            return Err(coded(
                "pairing_expired",
                "no pending pairing request; ask to pair again",
            ));
        };
        if !self.pending[index].device_id.is_empty() && self.pending[index].device_id != device {
            within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, true);
            self.audit("pair.confirm.refused");
            bail!("this request belongs to another device");
        }
        if supplied.len() != 6 || supplied != self.pending[index].code {
            within_rate(&mut self.failures, ip, now, FAILURES_PER_MINUTE, true);
            self.pending[index].attempts += 1;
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
        let id = (!device.is_empty() && device.len() <= 128)
            .then_some(device)
            .context("deviceId required (1..128 bytes)")?;
        let name = params["deviceName"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .unwrap_or(&self.pending[index].device_name)
            .to_owned();
        let result = self.register_device(id, &name)?;
        self.pending.remove(index);
        self.audit("pair.confirm.accepted");
        Ok(result)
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

pub async fn certificate(base: &Path) -> Result<(axum_server::tls_rustls::RustlsConfig, String)> {
    let path = base.join("identity.json");
    // One atomic file means a crash cannot leave a mismatched key/certificate pair.
    let identity: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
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
    #[test]
    fn a_phone_request_is_confirmed_with_the_code_shown_on_the_mac() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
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
        // Another device cannot use the code, even from the same address.
        assert!(
            s.confirm_pair(
                lan(5),
                &json!({"requestId":id,"code":code,"deviceId":"other"})
            )
            .is_err()
        );
        let result = s
            .confirm_pair(
                lan(5),
                &json!({"requestId":id,"code":code,"deviceId":"duo","deviceName":"Alex’s iPhone"}),
            )
            .unwrap();
        let token = result["token"].as_str().unwrap();
        s.authenticate("session", "duo", token).unwrap();
        assert_eq!(s.pending_list().as_array().unwrap().len(), 0);
        // Single use.
        assert!(
            s.confirm_pair(
                lan(5),
                &json!({"requestId":id,"code":code,"deviceId":"duo"})
            )
            .is_err()
        );
        // Only the hash of the token reaches disk.
        assert!(!fs::read_to_string(&s.path).unwrap().contains(token));
        // QR pairing keeps working next to it.
        let qr = s.pair();
        s.claim(&json!({"code":qr,"deviceId":"q","deviceName":"Q"}))
            .unwrap();
        assert_eq!(s.devices.len(), 2);
    }
    #[test]
    fn requests_expire_and_wrong_codes_burn_the_request() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
        let id = s
            .request_pair(lan(1), &json!({"deviceName":"P","deviceId":"p"}))
            .unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        let code = code_of(&mut s, &id);
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for n in 1..REQUEST_ATTEMPTS {
            let e = s
                .confirm_pair(lan(1), &json!({"requestId":id,"code":wrong,"deviceId":"p"}))
                .unwrap_err();
            assert_eq!(
                e.downcast_ref::<CodedError>().unwrap().code,
                "wrong_code",
                "attempt {n}"
            );
        }
        // The last wrong attempt destroys the request: even the right code no longer works.
        let e = s
            .confirm_pair(lan(1), &json!({"requestId":id,"code":wrong,"deviceId":"p"}))
            .unwrap_err();
        assert_eq!(
            e.downcast_ref::<CodedError>().unwrap().code,
            "pairing_expired"
        );
        assert!(
            s.confirm_pair(lan(1), &json!({"requestId":id,"code":code,"deviceId":"p"}))
                .is_err()
        );
        assert!(s.devices.is_empty());
        // Expiry.
        let id = s
            .request_pair(lan(2), &json!({"deviceName":"P","deviceId":"p"}))
            .unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        let code = code_of(&mut s, &id);
        s.pending[0].expires = Instant::now() - Duration::from_secs(1);
        let e = s
            .confirm_pair(lan(2), &json!({"requestId":id,"code":code,"deviceId":"p"}))
            .unwrap_err();
        assert_eq!(
            e.downcast_ref::<CodedError>().unwrap().code,
            "pairing_expired"
        );
        assert_eq!(s.pending_list().as_array().unwrap().len(), 0);
    }
    #[test]
    fn requests_and_wrong_codes_are_rate_limited_per_address() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Security::load(tmp.path()).unwrap();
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
        let mut s = Security::load(tmp.path()).unwrap();
        let mut refused = 0;
        let attacker = lan(99);
        for _ in 0..3 {
            let id = s
                .request_pair(attacker, &json!({"deviceName":"P","deviceId":"p"}))
                .unwrap()["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            for _ in 0..REQUEST_ATTEMPTS {
                match s.confirm_pair(
                    attacker,
                    &json!({"requestId":id,"code":"abcdef","deviceId":"p"}),
                ) {
                    Err(e) if e.downcast_ref::<CodedError>().unwrap().code == "rate_limited" => {
                        refused += 1
                    }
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
