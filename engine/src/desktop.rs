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
use std::{path::Path, sync::Arc};
use tokio::net::TcpListener;

#[derive(Clone)]
struct Control {
    shared: Shared,
    secret: Arc<String>,
    /// `--pair-host`; otherwise the LAN address is looked up for each code, so the QR follows an IP
    /// change or a VPN instead of pointing at the address the engine started with.
    host: Option<String>,
    port: u16,
    fingerprint: String,
}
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
    State(c): State<Control>,
    headers: HeaderMap,
    Json(msg): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let expected = format!("Bearer {}", c.secret);
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(&expected) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut h = c.shared.lock().await;
    match msg["type"].as_str().unwrap_or("") {
        "status" => {
            // The app reports its own version and "Update automatically" choice; the phone sees them in
            // engine.info, and the reply carries the signed catalogue's update push for the app to act on.
            if let Some(version) = msg["appVersion"].as_str().filter(|v| v.len() <= 32) {
                h.desktop.version = Some(version.to_owned());
            }
            if let Some(on) = msg["autoUpdate"]
                .as_bool()
                .or_else(|| msg["autoUpdate"].as_str().and_then(|s| s.parse().ok()))
            {
                h.desktop.auto_update = Some(on);
            }
            let release = h
                .releases
                .as_ref()
                .and_then(|r| r.releases().0)
                .map(|e| json!(e));
            Ok(Json(
                json!({"devices":h.security.list()["devices"],"pending":h.security.pending_list(),"codePairingPaused":h.security.code_pairing_paused(),"version":env!("CARGO_PKG_VERSION"),"accessibility":crate::computer::accessibility(),"input":crate::input::stats(),"release":release}),
            ))
        }
        "accessibility-prompt" => Ok(Json(
            json!({"accessibility":crate::computer::request_accessibility()}),
        )),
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
pub async fn serve(
    shared: Shared,
    path: &Path,
    host: Option<String>,
    port: u16,
    fingerprint: String,
) -> Result<tokio::task::JoinHandle<()>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let secret = security::secret();
    security::private_write(
        path,
        &serde_json::to_vec(
            &json!({"url":format!("http://{}/control",listener.local_addr()?),"secret":secret}),
        )?,
    )?;
    let app = Router::new()
        .route("/control", post(command))
        .with_state(Control {
            shared,
            secret: Arc::new(secret),
            host,
            port,
            fingerprint,
        });
    Ok(tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("Desktop control: {e}");
        }
    }))
}
