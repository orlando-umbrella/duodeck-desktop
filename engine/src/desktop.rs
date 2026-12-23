//! Private loopback control for the native settings app. No control routes on LAN.
use crate::{Shared, security};
use anyhow::Result;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};

/// What the control commands work on, once the engine has loaded it.
pub struct Ready {
    pub shared: Shared,
    /// `--pair-host`; otherwise the LAN address is looked up for each code, so the QR follows an IP
    /// change or a VPN instead of pointing at the address the engine started with.
    pub host: Option<String>,
    pub port: u16,
    pub fingerprint: String,
}
#[derive(Clone)]
struct Control {
    secret: Arc<String>,
    ready: watch::Receiver<Option<Arc<Ready>>>,
}
/// Set by the `quit` command: the settings app asks the engine to stop cleanly (where there is no SIGTERM to send).
pub static QUIT: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Commands other than `status` wait this long for the engine to finish starting.
const READY_WAIT: Duration = Duration::from_secs(15);
/// The address this computer would use to reach the LAN (the source address of a route to a
/// documentation address; nothing is sent).
fn lan_host() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|s| {
            s.connect("192.0.2.1:80").ok()?;
            Some(s.local_addr().ok()?.ip().to_string())
        })
        .unwrap_or_else(|| "localhost".into())
}
async fn command(
    State(mut c): State<Control>,
    headers: HeaderMap,
    Json(msg): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let expected = format!("Bearer {}", c.secret);
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(&expected) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let kind = msg["type"].as_str().unwrap_or("");
    // Accessibility asks tccd, which can be slow: never under the host lock, which every phone needs.
    match kind {
        "status" => {
            if msg["window"] == "true" {
                crate::trust::window_open();
            }
            if c.ready.borrow().is_none() {
                return Ok(Json(
                    json!({"starting":true,"devices":[],"pending":[],"version":crate::host::ENGINE_VERSION,"accessibility":crate::computer::accessibility_sample(),"screenRecording":crate::screen::screen_recording_sample()}),
                ));
            }
        }
        "quit" => {
            QUIT.notify_one();
            return Ok(Json(json!({"ok":true})));
        }
        "accessibility-prompt" => {
            crate::trust::prompted();
            let trusted = tokio::task::spawn_blocking(crate::computer::request_accessibility)
                .await
                .unwrap_or(false);
            return Ok(Json(json!({"accessibility":trusted})));
        }
        "screen-recording-prompt" => {
            let granted = tokio::task::spawn_blocking(crate::screen::request_screen_recording)
                .await
                .unwrap_or(false);
            return Ok(Json(json!({"screenRecording":granted})));
        }
        _ => {}
    }
    let c = tokio::time::timeout(READY_WAIT, c.ready.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|ready| ready.clone())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let accessibility = crate::computer::accessibility();
    let screen_recording = crate::screen::screen_recording();
    let mut h = c.shared.lock().await;
    match kind {
        "status" => {
            // The app reports its own version and "Update automatically" choice; the phone sees them in
            // engine.info, and the reply carries the signed catalogue's update push for the app to act on.
            let auto_update = msg["autoUpdate"]
                .as_bool()
                .or_else(|| msg["autoUpdate"].as_str().and_then(|s| s.parse().ok()));
            let check_now = h.desktop_poll(msg["appVersion"].as_str(), auto_update);
            let release = h
                .releases
                .as_ref()
                .and_then(|r| r.releases().0)
                .map(|e| json!(e));
            Ok(Json(
                json!({"devices":h.security.list()["devices"],"pending":h.security.pending_list(),"codePairingPaused":h.security.code_pairing_paused(),"version":crate::host::ENGINE_VERSION,"accessibility":accessibility,"accessibilityRestart":!accessibility && crate::trust::restart_needed(),"screenRecording":screen_recording,"input":crate::input::stats(),"release":release,"checkNow":check_now,"activity":crate::activity::report()}),
            ))
        }
        "ring" => Ok(Json(json!({"rung":h.ring_phones()}))),
        "pair.resume" => {
            h.security.resume_code_pairing();
            Ok(Json(json!({"codePairingPaused":false})))
        }
        "pair.cancel" => {
            let id = msg["requestId"].as_str().ok_or(StatusCode::BAD_REQUEST)?;
            Ok(Json(json!({"cancelled":h.security.cancel_pair(id)})))
        }
        "pair" => {
            let code = h.security.pair();
            let mut uri = reqwest::Url::parse("duodeck://pair").unwrap();
            uri.query_pairs_mut()
                .append_pair("host", &c.host.clone().unwrap_or_else(lan_host))
                .append_pair("port", &c.port.to_string())
                .append_pair("fp", &c.fingerprint)
                .append_pair("code", &code);
            Ok(Json(
                json!({"uri":uri.as_str(),"expiresIn":security::CODE_TTL.as_secs()}),
            ))
        }
        "revoke" => {
            let id = msg["deviceId"].as_str().ok_or(StatusCode::BAD_REQUEST)?;
            revoke(&mut h, id).map_err(|_| StatusCode::BAD_REQUEST)?;
            Ok(Json(json!({"removed":true})))
        }
        _ => Err(StatusCode::BAD_REQUEST),
    }
}
pub fn revoke(h: &mut crate::host::Host, id: &str) -> Result<()> {
    h.security.revoke(id)?;
    if let Some(session) = h.decks.get(id).map(|d| d.session.clone()) {
        h.remove_deck(id, &session);
    }
    Ok(())
}
/// The running control endpoint.
pub struct Server {
    path: PathBuf,
    secret: Arc<String>,
    ready: watch::Sender<Option<Arc<Ready>>>,
}
impl Server {
    pub fn ready(&self, ready: Ready) {
        self.ready.send_replace(Some(Arc::new(ready)));
    }
    /// Removes the control file, unless the next engine has already written its own there.
    pub fn close(&self) {
        let ours = std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|v| v["secret"] == self.secret.as_str());
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
/// Brings the control endpoint up before anything slow: until [`Server::ready`] it answers `status`
/// with `starting`, so the menu-bar app can tell a starting engine from a dead one. `pid` in the control
/// file lets the app check the engine is alive when it does not answer.
pub async fn serve(path: &Path) -> Result<Server> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let secret = Arc::new(security::secret());
    let (ready, receiver) = watch::channel(None);
    security::private_write(
        path,
        &serde_json::to_vec(
            &json!({"url":format!("http://{}/control",listener.local_addr()?),"secret":*secret,"pid":std::process::id()}),
        )?,
    )?;
    let app = Router::new()
        .route("/control", post(command))
        .with_state(Control {
            secret: secret.clone(),
            ready: receiver,
        });
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("Desktop control: {e}");
        }
    });
    Ok(Server {
        path: path.to_owned(),
        secret,
        ready,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn post(control: &Value, secret: &str, body: Value) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(control["url"].as_str().unwrap())
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {secret}"))
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = response.text().await.unwrap();
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    #[test]
    fn ring_reaches_each_connected_phone_with_the_computer_name() {
        let (_dir, mut host) = crate::tests::fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        host.decks.insert(
            "phone".into(),
            crate::host::Deck {
                session: "s".into(),
                relay: true,
                name: "Phone".into(),
                geometry: crate::model::Geometry {
                    rows: 1,
                    columns: 1,
                    dials: 0,
                    strip: false,
                },
                tx,
                slots: Default::default(),
            },
        );
        assert_eq!(host.ring_phones(), 1);
        let event = rx.try_recv().unwrap();
        assert_eq!(
            (&event["type"], &event["data"]["from"]),
            (&json!("ring"), &json!(host.computer_name))
        );
    }

    #[tokio::test]
    async fn control_answers_while_the_engine_is_still_starting() {
        let (_dir, host) = crate::tests::fixture();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("new/control.json");
        let server = serve(&path).await.unwrap();
        let control: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(control["pid"], std::process::id());
        let secret = control["secret"].as_str().unwrap().to_owned();

        assert_eq!(
            post(&control, "wrong", json!({"type":"status"})).await.0,
            401
        );
        let (status, body) = post(&control, &secret, json!({"type":"status"})).await;
        assert_eq!((status, &body["starting"]), (200, &json!(true)));

        // Anything else waits for the engine instead of failing.
        let waiting = tokio::spawn({
            let (control, secret) = (control.clone(), secret.clone());
            async move { post(&control, &secret, json!({"type":"pair"})).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        server.ready(Ready {
            shared: Arc::new(tokio::sync::Mutex::new(host)),
            host: Some("mac.test".into()),
            port: 7878,
            fingerprint: "ab".repeat(32),
        });
        let (status, body) = waiting.await.unwrap();
        assert_eq!(status, 200);
        assert!(body["uri"].as_str().unwrap().contains("mac.test"));
        let (_, body) = post(&control, &secret, json!({"type":"status"})).await;
        assert_eq!(body["starting"], Value::Null);
        assert!(body["activity"]["idleSeconds"].is_u64());
    }

    #[tokio::test]
    async fn closing_leaves_the_next_engines_control_file_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("control.json");
        let old = serve(&path).await.unwrap();
        let new = serve(&path).await.unwrap();
        old.close();
        assert!(path.exists());
        new.close();
        assert!(!path.exists());
    }
}
