//! Token-scoped property inspectors. The plugin port remains loopback-only.
use crate::{
    Shared,
    host::{Host, Sender},
    model::Plugin,
};
use anyhow::{Context, Result, bail};
use axum::{
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub struct Inspector {
    device: String,
    session: String,
    context: String,
    action: String,
    controller: String,
    plugin: String,
    pub(crate) expires: Instant,
    tx: Option<Sender>,
}
impl Inspector {
    pub fn belongs_to(&self, device: &str, session: &str) -> bool {
        self.device == device && self.session == session
    }
    pub fn plugin_is(&self, plugin: &str) -> bool {
        self.plugin == plugin
    }
}
impl Host {
    pub fn revoke_inspectors(&mut self, predicate: impl Fn(&Inspector) -> bool) {
        let tokens: Vec<_> = self
            .inspectors
            .iter()
            .filter(|(_, i)| predicate(i))
            .map(|(t, _)| t.clone())
            .collect();
        for token in tokens {
            if self.inspectors[&token].tx.is_some() {
                self.inspector_lifecycle(&token, "propertyInspectorDidDisappear");
            }
            self.inspectors.remove(&token);
        }
    }
    pub fn prune_inspectors(&mut self) {
        let expired: Vec<_> = self
            .inspectors
            .keys()
            .filter(|t| !self.inspector_valid(t))
            .cloned()
            .collect();
        for token in expired {
            if self.inspectors[&token].tx.is_some() {
                self.inspector_lifecycle(&token, "propertyInspectorDidDisappear");
            }
            self.inspectors.remove(&token);
        }
    }
    pub fn inspector_valid(&self, token: &str) -> bool {
        self.inspectors.get(token).is_some_and(|i| {
            i.expires > Instant::now()
                && self.decks.get(&i.device).is_some_and(|d| {
                    d.session == i.session
                        && d.slots.values().any(|s| {
                            s.context == i.context
                                && s.action == i.action
                                && s.plugin == i.plugin
                                && s.controller == i.controller
                        })
                })
        })
    }
    pub fn inspector_open(
        &mut self,
        device: &str,
        session: &str,
        slot_id: &str,
        origin: &str,
    ) -> Result<String> {
        self.prune_inspectors();
        if self.inspectors.len() >= 64 {
            bail!("too many open inspectors");
        }
        let deck = self
            .decks
            .get(device)
            .filter(|d| d.session == session && d.relay)
            .context("slots.show required")?;
        let slot = deck
            .slots
            .values()
            .find(|s| s.context == slot_id)
            .context("unknown slotId")?;
        let plugin = self
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == slot.plugin)
            .context("plugin not installed")?;
        let action = plugin
            .manifest
            .actions
            .iter()
            .find(|a| a.uuid == slot.action)
            .context("plugin no longer provides this action")?;
        let path = action
            .property_inspector_path
            .as_ref()
            .or(plugin.manifest.property_inspector_path.as_ref())
            .context("action has no property inspector")?;
        plugin.file(path.split('?').next().unwrap_or(path))?;
        let token = uuid::Uuid::new_v4().to_string();
        let url = format!("{origin}/inspector/{token}/{path}");
        self.inspectors.insert(
            token,
            Inspector {
                device: device.into(),
                session: session.into(),
                context: slot_id.into(),
                action: slot.action.clone(),
                controller: slot.controller.clone(),
                plugin: slot.plugin.clone(),
                expires: Instant::now() + Duration::from_secs(300),
                tx: None,
            },
        );
        Ok(url)
    }
    pub fn inspector_broadcast(&self, context: &str, msg: Value) {
        for (token, inspector) in &self.inspectors {
            if inspector.context == context
                && self.inspector_valid(token)
                && let Some(tx) = &inspector.tx
            {
                let _ = tx.send(msg.clone());
            }
        }
    }
    fn inspector_lifecycle(&self, token: &str, event: &str) {
        if let Some(i) = self.inspectors.get(token)
            && let Some(tx) = self.connections.get(&i.plugin)
        {
            let _ = tx.send(
                json!({"event":event,"context":i.context,"action":i.action,"device":i.device}),
            );
        }
    }
    pub fn inspector_command(&mut self, token: &str, mut msg: Value, tx: &Sender) -> Result<()> {
        if !self.inspector_valid(token) {
            bail!("inspector expired or slot hidden");
        }
        let i = &self.inspectors[token];
        if let Some(context) = msg.get("context")
            && context != token
            && context != &i.context
        {
            bail!("inspector context mismatch");
        }
        let context = i.context.clone();
        let plugin = i.plugin.clone();
        let device = i.device.clone();
        msg["context"] = json!(context);
        msg["action"] = json!(i.action);
        match msg["event"].as_str().unwrap_or("") {
            "sendToPlugin" => {
                if let Some(plugin) = self.connections.get(&plugin) {
                    let _ = plugin.send(msg);
                }
            }
            "getSettings" => {
                let deck = &self.decks[&device];
                let (pos, slot) = deck
                    .slots
                    .iter()
                    .find(|(_, s)| s.context == context)
                    .unwrap();
                let mut response =
                    self.action_event("didReceiveSettings", &device, *pos, deck, slot);
                if let Some(id) = msg.get("id") {
                    response["id"] = id.clone();
                }
                let _ = tx.send(response);
            }
            "setSettings" => {
                self.plugin_command(&plugin, msg)?;
                let deck = &self.decks[&device];
                let (pos, slot) = deck
                    .slots
                    .iter()
                    .find(|(_, s)| s.context == context)
                    .unwrap();
                if let Some(plugin) = self.connections.get(&plugin) {
                    let _ = plugin.send(self.action_event(
                        "didReceiveSettings",
                        &device,
                        *pos,
                        deck,
                        slot,
                    ));
                }
            }
            "getGlobalSettings" => {
                let mut response = json!({"event":"didReceiveGlobalSettings","payload":{"settings":self.store.globals.get(&plugin).cloned().unwrap_or(json!({}))}});
                if let Some(id) = msg.get("id") {
                    response["id"] = id.clone();
                }
                let _ = tx.send(response);
            }
            "setGlobalSettings" => {
                self.plugin_command(&plugin, msg)?;
                if let Some(plugin_tx) = self.connections.get(&plugin) {
                    let _ = plugin_tx.send(json!({"event":"didReceiveGlobalSettings","payload":{"settings":self.store.globals[&plugin]}}));
                }
            }
            "logMessage" | "openUrl" => self.plugin_command(&plugin, msg)?,
            _ => bail!("unsupported inspector command"),
        }
        Ok(())
    }
}

fn response(status: StatusCode, mime: &str, body: Vec<u8>) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
        .into_response()
}
pub async fn asset(
    State(shared): State<Shared>,
    Path((token, path)): Path<(String, String)>,
) -> Response {
    let host = shared.lock().await;
    if !host.inspector_valid(&token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let i = &host.inspectors[&token];
    let Some(plugin) = host.plugins.iter().find(|p| p.manifest.uuid == i.plugin) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path == "__duodeck.js" {
        let deck = &host.decks[&i.device];
        let (pos, slot) = deck
            .slots
            .iter()
            .find(|(_, s)| s.context == i.context)
            .unwrap();
        let action_info = host.action_event("willAppear", &i.device, *pos, deck, slot);
        let info = registration_info(plugin, &i.device, deck);
        let config =
            json!({"uuid":token,"info":info.to_string(),"actionInfo":action_info.to_string()});
        let js = format!(
            "const duodeck = {};\n{}",
            config,
            include_str!("inspector_bridge.js")
        );
        return response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            js.into_bytes(),
        );
    }
    let Ok(file) = plugin.file(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !file.is_file() || std::fs::metadata(&file).map_or(true, |m| m.len() > 16 * 1024 * 1024) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(mut bytes) = std::fs::read(&file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = match file.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "html" | "htm" => {
            let Ok(mut html) = String::from_utf8(bytes) else {
                return StatusCode::UNPROCESSABLE_ENTITY.into_response();
            };
            let script = format!("<script src=\"/inspector/{token}/__duodeck.js\"></script>");
            // ASCII-only: `to_lowercase` can change byte lengths, so its offsets are not valid in `html`.
            let lower = html.to_ascii_lowercase();
            let at = lower
                .find("<head")
                .and_then(|n| lower[n..].find('>').map(|end| n + end + 1))
                .unwrap_or(0);
            html.insert_str(at, &script);
            bytes = html.into_bytes();
            "text/html; charset=utf-8"
        }
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    response(StatusCode::OK, mime, bytes)
}
fn registration_info(plugin: &Plugin, device: &str, deck: &crate::host::Deck) -> Value {
    json!({"application":{"font":"Arial","language":"en","platform":if cfg!(target_os="macos") {"mac"} else {"windows"},"platformVersion":std::env::consts::OS,"version":"7.1.0"},"plugin":{"uuid":plugin.manifest.uuid,"version":plugin.manifest.version},"devicePixelRatio":2,"colors":{"buttonMouseOverBackgroundColor":"#333333","buttonPressedBackgroundColor":"#222222","buttonPressedBorderColor":"#444444","buttonPressedTextColor":"#ffffff","highlightColor":"#ff8800"},"devices":[{"id":device,"name":deck.name,"type":if deck.geometry.dials > 0 {7} else {0},"size":{"rows":deck.geometry.rows,"columns":deck.geometry.columns}}]})
}
pub async fn upgrade(
    State(shared): State<Shared>,
    Path(token): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if !shared.lock().await.inspector_valid(&token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |ws| socket(shared, token, ws))
        .into_response()
}
async fn socket(shared: Shared, token: String, socket: WebSocket) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let mut registered = false;
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = timer.tick() => {
                let mut host = shared.lock().await;
                if !host.inspector_valid(&token) { break; }
                // A page that is still connected stays valid; the 5 minutes only bound an unused link.
                if registered && let Some(i) = host.inspectors.get_mut(&token) { i.expires = Instant::now() + Duration::from_secs(300); }
            },
            msg = rx.recv(), if registered => { if let Some(msg) = msg { if sink.send(Message::Text(msg.to_string().into())).await.is_err() { break; } } else { break; } },
            frame = source.next() => {
                let msg = match frame { Some(Ok(Message::Text(text))) => serde_json::from_str::<Value>(&text).ok(), Some(Ok(Message::Ping(p))) => { if sink.send(Message::Pong(p)).await.is_err() { break; } continue; }, Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break, _ => continue };
                let Some(msg) = msg else { break; };
                let mut host = shared.lock().await;
                if !host.inspector_valid(&token) { break; }
                if !registered {
                    if msg["event"] != "registerPropertyInspector" || msg["uuid"] != token { break; }
                    let i = host.inspectors.get_mut(&token).unwrap();
                    if i.tx.is_some() { break; }
                    i.tx = Some(tx.clone());
                    registered = true;
                    host.inspector_lifecycle(&token, "propertyInspectorDidAppear");
                } else if let Err(e) = host.inspector_command(&token, msg, &tx) { eprintln!("Inspector command: {e}"); }
            }
        }
    }
    if registered {
        let mut host = shared.lock().await;
        host.inspector_lifecycle(&token, "propertyInspectorDidDisappear");
        if let Some(i) = host.inspectors.get_mut(&token) {
            i.tx = None;
        }
    }
    let _ = sink.send(Message::Close(None)).await;
}
