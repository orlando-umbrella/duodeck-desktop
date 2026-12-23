use crate::model::*;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf};
use tokio::sync::mpsc::UnboundedSender;

pub type Sender = UnboundedSender<Value>;
/// Internal frame a session loop treats as "close this socket" (never sent to a phone).
pub const CLOSE_SIGNAL: &str = "__close";
pub struct Slot {
    pub controller: String,
    pub feedback: crate::dials::Feedback,
    pub action: String,
    pub plugin: String,
    pub context: String,
    pub settings_key: String,
    pub phone_settings: Option<Value>,
    /// Bumped on every plugin `setSettings`; lets a stale `slots.show` echo be told from a real edit.
    pub rev: u64,
    pub state: usize,
    pub defaults: Vec<Visual>,
    pub visuals: Vec<Visual>,
    /// Live reading of a first-party tile (`slot.render` `value`); sent only when it changes.
    pub value: Option<Value>,
    pub value_at: Option<std::time::Instant>,
}
pub struct Deck {
    pub session: String,
    pub relay: bool,
    pub name: String,
    pub geometry: Geometry,
    pub tx: Sender,
    pub slots: HashMap<usize, Slot>,
}
pub struct Host {
    pub security: crate::security::Security,
    pub plugins: Vec<Plugin>,
    pub profile: Profile,
    pub store: Store,
    pub store_path: PathBuf,
    pub computer_name: String,
    pub decks: HashMap<String, Deck>,
    pub connections: HashMap<String, Sender>,
    pub inspectors: HashMap<String, crate::inspector::Inspector>,
    /// The signed catalogue, for its update push (`engine` / `app` blocks); `None` without one.
    pub releases: Option<std::sync::Arc<crate::install::remote::SignedCatalogue>>,
    /// What the menu-bar app last reported over the control socket.
    pub desktop: DesktopReport,
}
/// The menu-bar app's version and its "Update automatically" choice; both unknown until it reports
/// (an engine run from the command line never does).
#[derive(Default)]
pub struct DesktopReport {
    pub version: Option<String>,
    pub auto_update: Option<bool>,
    /// When the app last polled; it polls about every 2 s while it runs.
    pub reported_at: Option<std::time::Instant>,
    /// A phone asked for an update check (`update.check`); handed to the app on its next poll.
    pub check_requested: bool,
}
/// The release number this engine was packaged as (`package.sh --version`), else Cargo's version.
pub const ENGINE_VERSION: &str = match option_env!("DUODECK_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
/// The app counts as running when it polled within this long.
const APP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);
fn send(tx: &Sender, value: Value) {
    let _ = tx.send(value);
}
impl Host {
    /// Rings every connected phone (`ring` event, docs/PROTOCOL.md); returns how many it reached.
    pub fn ring_phones(&self) -> usize {
        let ring = json!({"type":"ring","data":{"from":self.computer_name}});
        self.decks
            .values()
            .filter(|d| d.tx.send(ring.clone()).is_ok())
            .count()
    }
    pub fn settings(&self, slot: &Slot) -> Value {
        if let Some(settings) = &slot.phone_settings {
            return settings.clone();
        }
        self.store
            .instances
            .get(&slot.settings_key)
            .cloned()
            .unwrap_or(json!({}))
    }
    pub(crate) fn action_event(
        &self,
        event: &str,
        device: &str,
        position: usize,
        deck: &Deck,
        slot: &Slot,
    ) -> Value {
        json!({"event": event, "action": slot.action, "context": slot.context, "device": device,
            "payload": {"controller":slot.controller, "coordinates": if slot.controller == "Encoder" { json!({"row":0,"column":position - crate::dials::ENCODER_OFFSET}) } else { json!({"row":position / deck.geometry.columns,"column":position % deck.geometry.columns}) },
            "settings":self.settings(slot),"resources":{},"state":slot.state,"isInMultiAction":false,"userDesiredState":slot.state}})
    }
    fn device_event(&self, event: &str, id: &str, deck: &Deck) -> Value {
        json!({"event":event,"device":id,"deviceInfo":{"name":deck.name,"type":if deck.geometry.dials > 0 {7} else {0},"size":{"rows":deck.geometry.rows,"columns":deck.geometry.columns}}})
    }
    pub fn plugin_registered(&mut self, id: &str, tx: Sender) -> Result<()> {
        if !self.plugins.iter().any(|p| p.manifest.uuid == id) {
            bail!("unknown plugin registration");
        }
        if self.connections.contains_key(id) {
            bail!("plugin already connected");
        }
        for (device, deck) in &self.decks {
            send(&tx, self.device_event("deviceDidConnect", device, deck));
            for (position, slot) in &deck.slots {
                if slot.plugin == id {
                    send(
                        &tx,
                        self.action_event("willAppear", device, *position, deck, slot),
                    );
                }
            }
        }
        self.connections.insert(id.to_owned(), tx);
        Ok(())
    }
    /// The newest authenticated session for a device wins: a phone that dropped off Wi-Fi without a
    /// FIN leaves a dead session holding the deck, and the reconnect must not be locked out by it.
    /// The old session is told to close; its later `remove_deck` is a no-op (session mismatch).
    fn take_over(&mut self, device: &str, session: &str) {
        let Some(old) = self.decks.get(device).filter(|d| d.session != session) else {
            return;
        };
        let (old_session, old_tx) = (old.session.clone(), old.tx.clone());
        self.remove_deck(device, &old_session);
        let _ = old_tx.send(json!({"type": CLOSE_SIGNAL}));
    }
    pub fn remove_deck(&mut self, device: &str, session: &str) {
        if self.decks.get(device).is_none_or(|d| d.session != session) {
            return;
        }
        let deck = self.decks.remove(device).unwrap();
        self.revoke_inspectors(|i| i.belongs_to(device, session));
        for (id, tx) in &self.connections {
            for (position, slot) in &deck.slots {
                if &slot.plugin == id {
                    send(
                        tx,
                        self.action_event("willDisappear", device, *position, &deck, slot),
                    );
                }
            }
            send(tx, json!({"event":"deviceDidDisconnect", "device":device}));
        }
    }
    pub fn register_deck(
        &mut self,
        device: &str,
        session: &str,
        name: &str,
        geometry: Geometry,
        tx: Sender,
        request_id: Value,
    ) -> Result<()> {
        geometry.validate()?;
        self.take_over(device, session);
        if self.decks.get(device).is_some_and(|d| d.relay) {
            bail!("slots.show selected; use slots.show to change the layout");
        }
        self.remove_deck(device, session);
        let mut deck = Deck {
            session: session.to_owned(),
            relay: false,
            name: name.to_owned(),
            geometry,
            tx,
            slots: HashMap::new(),
        };
        for (position, action) in &self.profile.keys {
            if *position >= deck.geometry.rows * deck.geometry.columns {
                continue;
            }
            // A profile may still name an action whose plugin was removed or updated away.
            let Some((plugin, manifest_action)) = self.plugins.iter().find_map(|p| {
                p.manifest
                    .actions
                    .iter()
                    .find(|a| &a.uuid == action)
                    .map(|a| (p, a))
            }) else {
                continue;
            };
            let mut visuals: Vec<_> = manifest_action
                .states
                .iter()
                .map(|s| Visual::from_manifest(plugin, s))
                .collect();
            if visuals.is_empty() {
                visuals.push(Visual::from_manifest(plugin, &json!({})));
            }
            deck.slots.insert(
                *position,
                Slot {
                    controller: "Keypad".into(),
                    feedback: Default::default(),
                    action: action.clone(),
                    plugin: plugin.manifest.uuid.clone(),
                    context: uuid::Uuid::new_v4().to_string(),
                    phone_settings: None,
                    rev: 0,
                    settings_key: format!("{device}:{position}:{action}"),
                    state: 0,
                    defaults: visuals.clone(),
                    visuals,
                    value: None,
                    value_at: None,
                },
            );
        }
        send(
            &deck.tx,
            json!({"id":request_id,"ok":true,"result":{"deviceId":device,"profile":self.profile.name,"page":0}}),
        );
        let keys: Vec<_> = (0..deck.geometry.rows * deck.geometry.columns)
            .map(|p| {
                deck.slots
                    .get(&p)
                    .map(|s| {
                        let mut value = s.visuals[s.state].render(p);
                        value["titleStyle"] = s.visuals[s.state].style.clone();
                        value
                    })
                    .unwrap_or(json!({"position":p,"image":null,"title":null,"titleStyle":{}}))
            })
            .collect();
        send(
            &deck.tx,
            json!({"type":"deck.snapshot","data":{"keys":keys,"dials":[]}}),
        );
        for (id, tx) in &self.connections {
            send(tx, self.device_event("deviceDidConnect", device, &deck));
            for (position, slot) in &deck.slots {
                if &slot.plugin == id {
                    send(
                        tx,
                        self.action_event("willAppear", device, *position, &deck, slot),
                    );
                }
            }
        }
        self.decks.insert(device.to_owned(), deck);
        Ok(())
    }
    pub fn key_event(
        &self,
        device: &str,
        session: &str,
        position: usize,
        down: bool,
    ) -> Result<()> {
        let deck = self
            .decks
            .get(device)
            .filter(|d| d.session == session)
            .ok_or_else(|| anyhow::anyhow!("deck not registered"))?;
        if deck
            .slots
            .get(&position)
            .is_some_and(|s| s.controller != "Keypad")
        {
            bail!("key input requires Keypad");
        }
        if let Some(slot) = deck.slots.get(&position)
            && slot.plugin == crate::computer::PLUGIN_ID
        {
            if down {
                let action = slot.action.clone();
                let settings = self.settings(slot);
                let tx = deck.tx.clone();
                let slot_id = slot.context.clone();
                tokio::spawn(async move {
                    let result = crate::computer::execute(&action, &settings).await;
                    let data = match result {
                        Ok(()) => json!({"slotId":slot_id,"kind":"ok"}),
                        Err(e) => json!({"slotId":slot_id,"kind":"error","message":e.to_string()}),
                    };
                    send(&tx, json!({"type":"alert","data":data}));
                });
            } else if slot.action == "com.duodeck.computer.push-to-talk" {
                let action = slot.action.clone();
                let settings = self.settings(slot);
                tokio::spawn(async move {
                    let _ = crate::computer::release(&action, &settings).await;
                });
            }
            return Ok(());
        }
        if let Some(slot) = deck.slots.get(&position)
            && let Some(tx) = self.connections.get(&slot.plugin)
        {
            send(
                tx,
                self.action_event(
                    if down { "keyDown" } else { "keyUp" },
                    device,
                    position,
                    deck,
                    slot,
                ),
            );
        }
        Ok(())
    }
    pub fn plugin_command(&mut self, plugin_id: &str, msg: Value) -> Result<()> {
        let event = msg["event"].as_str().unwrap_or("");
        match event {
            "logMessage" => {
                eprintln!("[{plugin_id}] {}", msg["payload"]["message"]);
                return Ok(());
            }
            "openUrl" => {
                let url = msg["payload"]["url"].as_str().unwrap_or("");
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    bail!("openUrl only supports http(s)");
                }
                #[cfg(target_os = "macos")]
                {
                    tokio::spawn({
                        let url = url.to_owned();
                        async move {
                            if let Err(e) = tokio::process::Command::new("/usr/bin/open")
                                .args(["--", url.as_str()])
                                .status()
                                .await
                            {
                                eprintln!("openUrl: {e}");
                            }
                        }
                    });
                }
                return Ok(());
            }
            "setGlobalSettings" => {
                if !msg["payload"].is_object() {
                    bail!("settings must be an object");
                }
                self.store
                    .globals
                    .insert(plugin_id.to_owned(), msg["payload"].clone());
                return self.store.save(&self.store_path);
            }
            "getGlobalSettings" => {
                let mut response = json!({"event":"didReceiveGlobalSettings","payload":{"settings":self.store.globals.get(plugin_id).cloned().unwrap_or(json!({}))}});
                if let Some(id) = msg.get("id") {
                    response["id"] = id.clone();
                }
                if let Some(tx) = self.connections.get(plugin_id) {
                    send(tx, response);
                }
                return Ok(());
            }
            _ => {}
        }
        let context = msg["context"].as_str().unwrap_or("");
        let location = self.decks.iter().find_map(|(device, deck)| {
            deck.slots
                .iter()
                .find(|(_, s)| s.context == context && s.plugin == plugin_id)
                .map(|(p, _)| (device.clone(), *p))
        });
        let Some((device, position)) = location else {
            bail!("unknown context or unsupported command: {event}");
        };
        if event == "sendToPropertyInspector" {
            self.inspector_broadcast(context, json!({"event":event,"action":msg.get("action").cloned().unwrap_or_else(|| json!(self.decks[&device].slots[&position].action)),"context":context,"payload":msg["payload"]}));
            return Ok(());
        }
        if event == "setFeedback" && self.decks[&device].slots[&position].controller != "Encoder" {
            return self.key_feedback(plugin_id, &device, position, &msg);
        }
        if matches!(
            event,
            "setFeedback" | "setFeedbackLayout" | "setTriggerDescription"
        ) {
            return self.dial_feedback(plugin_id, &device, position, &msg);
        }
        if event == "getSettings" {
            let deck = &self.decks[&device];
            let mut response = self.action_event(
                "didReceiveSettings",
                &device,
                position,
                deck,
                &deck.slots[&position],
            );
            if let Some(id) = msg.get("id") {
                response["id"] = id.clone();
            }
            if let Some(tx) = self.connections.get(plugin_id) {
                send(tx, response);
            }
            return Ok(());
        }
        if event == "setSettings" {
            if !msg["payload"].is_object() {
                bail!("settings must be an object");
            }
            let deck = &self.decks[&device];
            let mut response = self.action_event(
                "didReceiveSettings",
                &device,
                position,
                deck,
                &deck.slots[&position],
            );
            response["payload"]["settings"] = msg["payload"].clone();
            self.inspector_broadcast(context, response);
            let deck = self.decks.get_mut(&device).unwrap();
            let slot = deck.slots.get_mut(&position).unwrap();
            if deck.relay {
                slot.phone_settings = Some(msg["payload"].clone());
                slot.rev += 1;
                send(
                    &deck.tx,
                    json!({"type":"slot.settings","data":{"slotId":slot.context,"settings":msg["payload"],"rev":slot.rev}}),
                );
                return Ok(());
            }
            let key = slot.settings_key.clone();
            self.store.instances.insert(key, msg["payload"].clone());
            return self.store.save(&self.store_path);
        }
        let plugin = self
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == plugin_id)
            .ok_or_else(|| anyhow::anyhow!("plugin {plugin_id} is not installed"))?;
        let deck = self.decks.get_mut(&device).unwrap();
        let slot = deck.slots.get_mut(&position).unwrap();
        match event {
            "setTitle" | "setImage" => {
                // Software-only updates have no phone hardware target.
                if msg["payload"]["target"] == 2 {
                    return Ok(());
                }
                let state = msg["payload"]
                    .get("state")
                    .map(|s| {
                        s.as_u64()
                            .map(|n| n as usize)
                            .ok_or_else(|| anyhow::anyhow!("invalid state"))
                    })
                    .transpose()?;
                if state.is_some_and(|s| s >= slot.visuals.len()) {
                    bail!("invalid state");
                }
                for (index, visual) in slot.visuals.iter_mut().enumerate() {
                    if state.is_some_and(|s| s != index) {
                        continue;
                    }
                    if event == "setTitle" {
                        visual.title = msg["payload"]["title"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| slot.defaults[index].title.clone());
                    } else {
                        visual.image = match msg["payload"]["image"].as_str() {
                            Some(name) => plugin.image(name),
                            None => slot.defaults[index].image.clone(),
                        };
                    }
                }
            }
            "setState" => {
                let state = msg["payload"]["state"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("invalid state"))?
                    as usize;
                if state >= slot.visuals.len() {
                    bail!("state out of range");
                }
                slot.state = state;
            }
            "showOk" | "showAlert" => {
                send(
                    &deck.tx,
                    json!({"type":"alert","data": if deck.relay { json!({"slotId":slot.context,"kind":if event=="showOk" {"ok"} else {"error"}}) } else { json!({"position":position,"kind":if event=="showOk" {"ok"} else {"error"}}) }}),
                );
                return Ok(());
            }
            _ => bail!("unsupported plugin command {event}"),
        }
        send(&deck.tx, Self::render(deck, position));
        Ok(())
    }
}

impl Host {
    /// `setFeedback` on a key: allowed for actions that declare a live face
    /// (`declared.rs`); the reading becomes the slot's `slot.render` `value`.
    fn key_feedback(
        &mut self,
        plugin_id: &str,
        device: &str,
        position: usize,
        msg: &Value,
    ) -> Result<()> {
        let action_id = self.decks[device].slots[&position].action.clone();
        let live = self
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == plugin_id)
            .and_then(|p| p.manifest.actions.iter().find(|a| a.uuid == action_id))
            .and_then(|a| a.duodeck.as_ref())
            .and_then(|d| d.live);
        let Some(live) = live else {
            bail!("feedback on a key needs a declared DuoDeck Live face");
        };
        let value = live.feedback_value(&msg["payload"])?;
        let deck = self.decks.get_mut(device).unwrap();
        let slot = deck.slots.get_mut(&position).unwrap();
        if slot.value.as_ref() == Some(&value) {
            return Ok(());
        }
        slot.value = Some(value);
        slot.value_at = Some(std::time::Instant::now());
        if deck.relay {
            send(&deck.tx, Self::render(deck, position));
        }
        Ok(())
    }
    pub(crate) fn render(deck: &Deck, position: usize) -> Value {
        let slot = &deck.slots[&position];
        if slot.controller == "Encoder" {
            return slot.feedback.render(&slot.context);
        }
        if deck.relay {
            let visual = &slot.visuals[slot.state];
            let mut render = json!({"type":"slot.render","data":{"slotId":slot.context,"image":visual.image,"title":visual.title,"state":slot.state,"titleStyle":visual.style}});
            if let Some(value) = &slot.value {
                render["data"]["value"] = value.clone();
            }
            render
        } else {
            json!({"type":"key.render","data":slot.visuals[slot.state].render(position)})
        }
    }
    pub fn add_plugin(&mut self, plugin: Plugin) {
        let id = plugin.manifest.uuid.clone();
        self.plugins.retain(|p| p.manifest.uuid != id);
        self.plugins.push(plugin);
        self.reconcile_plugin(&id);
    }
    pub fn remove_plugin(&mut self, id: &str) -> Option<Plugin> {
        self.drop_plugin_connection(id);
        let idx = self.plugins.iter().position(|p| p.manifest.uuid == id)?;
        let plugin = self.plugins.remove(idx);
        self.reconcile_plugin(id);
        Some(plugin)
    }
    /// Forgets the plugin's socket and closes its inspectors (the process is gone or about to be replaced).
    pub fn drop_plugin_connection(&mut self, id: &str) {
        self.connections.remove(id);
        self.revoke_inspectors(|i| i.plugin_is(id));
    }
    /// Brings visible slots in line with the installed plugin after an install, update or removal:
    /// slots whose plugin or action is gone are dropped, the rest get fresh states and a valid state index.
    fn reconcile_plugin(&mut self, id: &str) {
        let plugin = self.plugins.iter().find(|p| p.manifest.uuid == id);
        for deck in self.decks.values_mut() {
            deck.slots.retain(|_, slot| {
                if slot.plugin != id {
                    return true;
                }
                let Some((plugin, action)) = plugin.and_then(|p| {
                    p.manifest
                        .actions
                        .iter()
                        .find(|a| a.uuid == slot.action)
                        .map(|a| (p, a))
                }) else {
                    return false;
                };
                if !action.controllers.contains(&slot.controller) {
                    return false;
                }
                let mut visuals: Vec<_> = action
                    .states
                    .iter()
                    .map(|s| Visual::from_manifest(plugin, s))
                    .collect();
                if visuals.is_empty() {
                    visuals.push(Visual::from_manifest(plugin, &json!({})));
                }
                if slot.state >= visuals.len() {
                    slot.state = 0;
                }
                slot.defaults = visuals.clone();
                slot.visuals = visuals;
                true
            });
        }
        self.prune_inspectors();
    }
    pub fn plugin_list(&self) -> Vec<Value> {
        let mut list: Vec<Value> = self
            .plugins
            .iter()
            .map(|p| {
                json!({
                    "id": p.manifest.uuid,
                    "name": if p.manifest.name.is_empty() { &p.manifest.uuid } else { &p.manifest.name },
                    "version": p.manifest.version,
                    "connected": self.connections.contains_key(&p.manifest.uuid),
                    "builtin": false,
                    "sideloaded": p.sideloaded.is_some(),
                    "sha256": p.sideloaded,
                    "icon": p.plugin_icon(),
                    "actions": p.manifest.actions.iter().map(|a| action_descriptor(p, a)).collect::<Vec<_>>(),
                })
            })
            .collect();
        let mut builtin = crate::computer::info();
        if let Some(obj) = builtin.as_object_mut() {
            obj.entry("name").or_insert_with(|| json!("Computer"));
            obj.entry("connected").or_insert_with(|| json!(true));
        }
        list.push(builtin);
        list
    }
    pub fn engine_info(&self) -> Value {
        let mut plugins: Vec<Value> = self.plugins.iter().map(|p| json!({
            "id":p.manifest.uuid,"version":p.manifest.version,
            "connected":self.connections.contains_key(&p.manifest.uuid),
            "name":if p.manifest.name.is_empty() { &p.manifest.uuid } else { &p.manifest.name },
            "icon":p.plugin_icon(),
            "sideloaded":p.sideloaded.is_some(),
            "actions":p.manifest.actions.iter().map(|a| action_descriptor(p,a)).collect::<Vec<_>>()
        })).collect();
        let builtin = crate::computer::info();
        plugins.push(builtin.clone());
        json!({"os":std::env::consts::OS,"computerName":self.computer_name,"plugins":plugins,"builtins":builtin["actions"],"permissions":{"accessibility":crate::computer::accessibility(),"screenRecording":crate::screen::screen_recording()},"screen":crate::screen::capability(),"engineVersion":ENGINE_VERSION,"pluginUpload":{"maxBytes":crate::install::sideload::MAX_UPLOAD_BYTES},"appIcon":cfg!(target_os="macos").then(|| json!({"maxSize":crate::apps::ICON_MAX_SIZE})),"slotLevel":{"actions":crate::knobs::LEVEL_ACTIONS},"catalogueRefresh":true,"obsConnection":true,"autoUpdate":self.desktop.auto_update,"update":self.update_info()})
    }
    /// The menu-bar app's status poll: remembers what it reports and hands it a pending update check.
    /// Returns true when the app should check for updates now.
    pub fn desktop_poll(&mut self, version: Option<&str>, auto_update: Option<bool>) -> bool {
        if let Some(version) = version.filter(|v| !v.is_empty() && v.len() <= 32) {
            self.desktop.version = Some(version.to_owned());
        }
        if let Some(on) = auto_update {
            self.desktop.auto_update = Some(on);
        }
        self.desktop.reported_at = Some(std::time::Instant::now());
        std::mem::take(&mut self.desktop.check_requested)
    }
    /// `update.check` from a paired phone: asks the menu-bar app to run a Sparkle check now (it installs at
    /// once when automatic updates are on). `checking`: the app is running and got the request;
    /// `updating`: it will also install without asking (a newer release is listed, or none is known yet).
    pub fn request_update_check(&mut self) -> Value {
        use crate::install::catalogue::version_lt;
        let running = self
            .desktop
            .reported_at
            .is_some_and(|at| at.elapsed() < APP_ALIVE);
        if running {
            self.desktop.check_requested = true;
        }
        let current = self
            .desktop
            .version
            .clone()
            .unwrap_or_else(|| ENGINE_VERSION.to_owned());
        let latest = self
            .releases
            .as_ref()
            .and_then(|r| r.releases().0)
            .map(|e| e.latest);
        let newer = latest.as_deref().is_none_or(|l| version_lt(&current, l));
        let updating = running && self.desktop.auto_update != Some(false) && newer;
        json!({"current": current, "latest": latest, "checking": running, "updating": updating})
    }
    /// The update push as the phone sees it: whether the Mac app is out of date (`available`) or too old
    /// (`desktopBelowMinimum`, the phone says "Update DuoDeck on your Mac"), and the oldest phone build
    /// the catalogue still supports (`appMinimumBuild`). Comes only from the signed catalogue.
    pub fn update_info(&self) -> Value {
        use crate::install::catalogue::version_lt;
        let (engine, app) = self
            .releases
            .as_ref()
            .map(|r| r.releases())
            .unwrap_or_default();
        let version = self.desktop.version.as_deref();
        let latest = engine.as_ref().map(|e| e.latest.as_str());
        let minimum = engine.as_ref().and_then(|e| e.minimum.as_deref());
        json!({
            "desktopVersion": version,
            "latest": latest,
            "minimum": minimum,
            "urgent": engine.as_ref().is_some_and(|e| e.urgent),
            "available": matches!((version, latest), (Some(v), Some(l)) if version_lt(v, l)),
            "desktopBelowMinimum": matches!((version, minimum), (Some(v), Some(m)) if version_lt(v, m)),
            "appMinimumBuild": app.map(|a| a.minimum_build),
        })
    }
    pub fn slot_event(&self, device: &str, session: &str, slot_id: &str, down: bool) -> Result<()> {
        let deck = self
            .decks
            .get(device)
            .filter(|d| d.session == session && d.relay)
            .ok_or_else(|| anyhow::anyhow!("slots.show required"))?;
        let position = deck
            .slots
            .iter()
            .find(|(_, s)| s.context == slot_id)
            .map(|(p, _)| *p)
            .ok_or_else(|| anyhow::anyhow!("unknown slotId"))?;
        self.key_event(device, session, position, down)
    }
    /// Why this one slot cannot be shown on this computer, if it cannot (the per-slot rules of
    /// `show_slots`; duplicate ids and positions across the set are checked there).
    fn slot_problem(
        &self,
        device: &str,
        item: &VisibleSlot,
        geometry: &Geometry,
    ) -> Option<String> {
        if !matches!(item.controller.as_str(), "Keypad" | "Encoder") {
            return Some("controller must be Keypad or Encoder".into());
        }
        let limit = if item.controller == "Encoder" {
            geometry.dials
        } else {
            geometry.rows * geometry.columns
        };
        if item.position >= limit || !item.settings.is_object() {
            return Some("position is outside the geometry, or settings is not an object".into());
        }
        if item.slot_id.is_empty() || item.slot_id.len() > 128 {
            return Some("slotId must be 1..128 bytes".into());
        }
        if self
            .decks
            .iter()
            .any(|(id, d)| id != device && d.slots.values().any(|s| s.context == item.slot_id))
        {
            return Some("slotId already visible on another device".into());
        }
        let states = if crate::computer::is_action(&item.action) {
            if !crate::computer::controllers(&item.action).contains(&item.controller.as_str()) {
                return Some("action does not support controller".into());
            }
            1
        } else {
            let action = self
                .plugins
                .iter()
                .flat_map(|p| &p.manifest.actions)
                .find(|a| a.uuid == item.action);
            let Some(action) = action else {
                return Some(format!("action not installed: {}", item.action));
            };
            if !action.controllers.contains(&item.controller) {
                return Some("action does not support controller".into());
            }
            action.states.len().max(1)
        };
        (item.state >= states).then(|| "state out of range".into())
    }
    pub fn show_slots(
        &mut self,
        device: &str,
        session: &str,
        name: &str,
        tx: Sender,
        params: &Value,
        request_id: Value,
    ) -> Result<()> {
        let incoming: Vec<VisibleSlot> = serde_json::from_value(params["slots"].clone())?;
        self.take_over(device, session);
        let old = self.decks.get(device);
        let geometry = if let Some(g) = params.get("geometry") {
            serde_json::from_value::<Geometry>(g.clone())?
        } else {
            old.map(|d| d.geometry.clone()).unwrap_or(Geometry {
                rows: 16,
                columns: 16,
                dials: 0,
                strip: false,
            })
        };
        geometry.validate()?;
        // `partial: true` skips slots that cannot be shown (action not installed on this computer,
        // wrong controller, bad state or position) and reports them, instead of refusing the whole deck.
        let partial = params["partial"].as_bool().unwrap_or(false);
        let mut rejected = Vec::new();
        let incoming: Vec<VisibleSlot> = if partial {
            incoming
                .into_iter()
                .filter(|item| match self.slot_problem(device, item, &geometry) {
                    Some(message) => {
                        rejected.push(json!({"slotId":item.slot_id,"message":message}));
                        false
                    }
                    None => true,
                })
                .collect()
        } else {
            incoming
        };
        let mut slots = HashMap::new();
        let mut ids = std::collections::HashSet::new();
        let mut incoming_revs: HashMap<String, u64> = HashMap::new();
        for item in incoming {
            if let Some(rev) = item.rev {
                incoming_revs.insert(item.slot_id.clone(), rev);
            }
            if item.slot_id.is_empty()
                || item.slot_id.len() > 128
                || !ids.insert(item.slot_id.clone())
            {
                bail!("slotId must be unique and 1..128 bytes");
            }
            if !matches!(item.controller.as_str(), "Keypad" | "Encoder")
                || item.position
                    >= if item.controller == "Encoder" {
                        geometry.dials
                    } else {
                        geometry.rows * geometry.columns
                    }
                || !item.settings.is_object()
            {
                bail!("invalid controller, position or settings");
            }
            if self
                .decks
                .iter()
                .any(|(id, d)| id != device && d.slots.values().any(|s| s.context == item.slot_id))
            {
                bail!("slotId already visible on another device");
            }
            let mut feedback = crate::dials::Feedback::default();
            let (plugin_id, mut visuals) = if crate::computer::is_action(&item.action) {
                if !crate::computer::controllers(&item.action).contains(&item.controller.as_str()) {
                    bail!("action does not support controller");
                }
                if let Some(kind) = crate::knobs::Kind::of(&item.action) {
                    feedback = crate::knobs::initial_feedback(kind);
                }
                (
                    crate::computer::PLUGIN_ID.to_owned(),
                    vec![Visual {
                        image: None,
                        title: None,
                        style: json!({}),
                    }],
                )
            } else {
                let plugin = self
                    .plugins
                    .iter()
                    .find(|p| p.manifest.actions.iter().any(|a| a.uuid == item.action))
                    .ok_or_else(|| anyhow::anyhow!("action not installed: {}", item.action))?;
                let action = plugin
                    .manifest
                    .actions
                    .iter()
                    .find(|a| a.uuid == item.action)
                    .unwrap();
                if !action.controllers.contains(&item.controller) {
                    bail!("action does not support controller");
                }
                if item.controller == "Encoder" {
                    feedback = crate::dials::Feedback::from_manifest(plugin, &action.encoder)?;
                }
                (
                    plugin.manifest.uuid.clone(),
                    action
                        .states
                        .iter()
                        .map(|v| Visual::from_manifest(plugin, v))
                        .collect(),
                )
            };
            if visuals.is_empty() {
                visuals.push(Visual {
                    image: None,
                    title: None,
                    style: json!({}),
                });
            }
            if item.state >= visuals.len() {
                bail!("state out of range");
            }
            let position = item.position
                + if item.controller == "Encoder" {
                    crate::dials::ENCODER_OFFSET
                } else {
                    0
                };
            let slot = Slot {
                controller: item.controller,
                feedback,
                action: item.action,
                plugin: plugin_id,
                context: item.slot_id,
                settings_key: String::new(),
                phone_settings: Some(item.settings),
                rev: 0,
                state: item.state,
                defaults: visuals.clone(),
                visuals,
                value: None,
                value_at: None,
            };
            if slots.insert(position, slot).is_some() {
                bail!("duplicate position");
            }
        }
        // Validation above is atomic: no lifecycle changes occur for an invalid full set.
        let previous = self.decks.remove(device);
        let mut deck = Deck {
            session: session.into(),
            relay: true,
            name: name.into(),
            geometry,
            tx,
            slots,
        };
        // The phone echoes every `slot.settings` back in a full `slots.show`. An echo older than the
        // engine's own revision (two quick plugin writes S1, S2 -> echo of S1) must not roll S2 back.
        for slot in deck.slots.values_mut() {
            let old = previous
                .as_ref()
                .filter(|d| d.relay)
                .and_then(|d| d.slots.values().find(|s| s.context == slot.context));
            if let Some(old) = old {
                slot.rev = old.rev;
                if incoming_revs
                    .get(&slot.context)
                    .is_some_and(|r| *r < old.rev)
                {
                    slot.phone_settings = old.phone_settings.clone();
                }
            }
        }
        let same_geometry = previous.as_ref().is_some_and(|d| {
            d.geometry.rows == deck.geometry.rows
                && d.geometry.columns == deck.geometry.columns
                && d.geometry.dials == deck.geometry.dials
                && d.geometry.strip == deck.geometry.strip
        });
        let retained = |position: &usize, slot: &Slot| {
            previous
                .as_ref()
                .filter(|d| d.relay && same_geometry)
                .and_then(|d| d.slots.get(position))
                .is_some_and(|s| {
                    s.context == slot.context
                        && s.action == slot.action
                        && s.controller == slot.controller
                })
        };
        if let Some(old) = &previous {
            for (position, slot) in &old.slots {
                if !deck
                    .slots
                    .get(position)
                    .is_some_and(|s| retained(position, s))
                    && let Some(plugin) = self.connections.get(&slot.plugin)
                {
                    send(
                        plugin,
                        self.action_event("willDisappear", device, *position, old, slot),
                    );
                }
            }
        }
        send(
            &deck.tx,
            if partial {
                json!({"id":request_id,"ok":true,"result":{"slots":deck.slots.len(),"rejected":rejected}})
            } else {
                json!({"id":request_id,"ok":true,"result":{"slots":deck.slots.len()}})
            },
        );
        for (id, plugin) in &self.connections {
            if previous.is_none() {
                send(plugin, self.device_event("deviceDidConnect", device, &deck));
            } else if !same_geometry {
                send(plugin, self.device_event("deviceDidChange", device, &deck));
            }
            for (position, slot) in &deck.slots {
                if &slot.plugin == id {
                    if !retained(position, slot) {
                        send(
                            plugin,
                            self.action_event("willAppear", device, *position, &deck, slot),
                        );
                    } else if previous.as_ref().unwrap().slots[position].phone_settings
                        != slot.phone_settings
                    {
                        send(
                            plugin,
                            self.action_event("didReceiveSettings", device, *position, &deck, slot),
                        );
                    }
                }
            }
        }
        for (position, slot) in &mut deck.slots {
            if retained(position, slot) {
                let old = &previous.as_ref().unwrap().slots[position];
                // A plugin update can change the state count; stale visuals would leave `state` out of range.
                if old.visuals.len() == slot.visuals.len() {
                    slot.visuals = old.visuals.clone();
                }
                slot.feedback = old.feedback.clone();
                slot.value = old.value.clone();
                slot.value_at = old.value_at;
            }
        }
        let shows_tile = deck.slots.values().any(|s| {
            s.plugin == crate::computer::PLUGIN_ID && crate::tiles::Kind::of(&s.action).is_some()
        });
        for position in deck.slots.keys() {
            send(&deck.tx, Self::render(&deck, *position));
        }
        self.decks.insert(device.into(), deck);
        crate::knobs::WAKE.notify_one();
        if shows_tile {
            crate::tiles::WAKE.notify_one();
        }
        self.prune_inspectors();
        if let Some(old) = previous {
            let deck = &self.decks[device];
            for (pos, slot) in &deck.slots {
                if old.slots.get(pos).is_some_and(|s| {
                    s.context == slot.context && s.phone_settings != slot.phone_settings
                }) {
                    self.inspector_broadcast(
                        &slot.context,
                        self.action_event("didReceiveSettings", device, *pos, deck, slot),
                    );
                }
            }
        }
        Ok(())
    }
}

/// One installed action as the phone sees it in `engine.info` and `plugin.list`.
/// `icon` is the action-list icon (falls back to the key image), `keyImage` the default key look; both
/// are PNG data URLs (`@2x` preferred) or null.
/// `duodeck` (declared settings, icon and live face) is present only when the manifest declares it.
fn action_descriptor(plugin: &Plugin, action: &crate::model::Action) -> Value {
    let description = [&action.tooltip, &plugin.manifest.description]
        .into_iter()
        .find(|text| !text.is_empty());
    let mut descriptor = json!({
        "uuid": action.uuid,
        "name": action.name,
        "description": description,
        "icon": plugin.action_icon(action),
        "keyImage": plugin.key_image(action),
        "controllers": action.controllers,
    });
    if let Some(declared) = &action.duodeck {
        descriptor["duodeck"] = declared.to_json();
    }
    descriptor
}
