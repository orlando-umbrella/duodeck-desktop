use super::*;
use std::fs;
use tokio::sync::mpsc;

pub(crate) fn fixture() -> (tempfile::TempDir, Host) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("com.test.sdPlugin");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("plugin.js"), "").unwrap();
    fs::write(
        root.join("key.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    fs::write(root.join("manifest.json"),json!({"UUID":"com.test","Version":"1.0.0","Nodejs":{"Version":"24"},"CodePath":"plugin.js","Actions":[{"UUID":"com.test.action","States":[{"Image":"key","Title":"zero"},{"Title":"one"}]}]}).to_string()).unwrap();
    let plugins = Plugin::discover(dir.path()).unwrap();
    let store_path = dir.path().join("settings.json");
    let host = Host {
        security: {
            let mut s = crate::security::Security::load(dir.path()).unwrap();
            s.insecure_fixture = true;
            s
        },
        plugins,
        profile: Profile {
            name: "Default".into(),
            keys: [(0, "com.test.action".into())].into(),
        },
        store: Store::load(&store_path).unwrap(),
        store_path,
        computer_name: "Test Mac".into(),
        decks: HashMap::new(),
        connections: HashMap::new(),
        inspectors: HashMap::new(),
        releases: None,
        desktop: Default::default(),
    };
    (dir, host)
}
fn register(host: &mut Host, device: &str) -> mpsc::UnboundedReceiver<Value> {
    let (tx, rx) = mpsc::unbounded_channel();
    host.register_deck(
        device,
        "session",
        "Phone",
        Geometry {
            rows: 3,
            columns: 5,
            dials: 0,
            strip: false,
        },
        tx,
        json!(2),
    )
    .unwrap();
    rx
}
fn context(host: &Host) -> String {
    host.decks["phone"].slots[&0].context.clone()
}
fn command(host: &mut Host, event: &str, payload: Value) {
    host.plugin_command(
        "com.test",
        json!({"event":event,"context":context(host),"payload":payload}),
    )
    .unwrap();
}
#[test]
fn lifecycle_geometry_and_routing() {
    let (_dir, mut host) = fixture();
    let mut phone = register(&mut host, "phone");
    assert_eq!(phone.try_recv().unwrap()["ok"], true);
    let snapshot = phone.try_recv().unwrap();
    assert_eq!(snapshot["data"]["keys"].as_array().unwrap().len(), 15);
    assert!(
        snapshot["data"]["keys"][0]["image"]
            .as_str()
            .unwrap()
            .starts_with("data:image/svg+xml;base64,")
    );
    // Plugin can register after the phone, as well as before it.
    let (tx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", tx).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "deviceDidConnect");
    let appear = plugin.try_recv().unwrap();
    assert_eq!(appear["event"], "willAppear");
    assert_eq!(
        appear["payload"]["coordinates"],
        json!({"row":0,"column":0})
    );
    host.key_event("phone", "session", 0, true).unwrap();
    host.key_event("phone", "session", 0, false).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "keyDown");
    assert_eq!(plugin.try_recv().unwrap()["event"], "keyUp");
    assert!(host.key_event("phone", "wrong-session", 0, true).is_err());
    host.remove_deck("phone", "wrong-session");
    assert!(host.decks.contains_key("phone"));
    host.remove_deck("phone", "session");
    assert_eq!(plugin.try_recv().unwrap()["event"], "willDisappear");
    assert_eq!(plugin.try_recv().unwrap()["event"], "deviceDidDisconnect");
}
#[test]
fn state_specific_render_and_alerts() {
    let (_dir, mut host) = fixture();
    let mut rx = register(&mut host, "phone");
    rx.try_recv().unwrap();
    rx.try_recv().unwrap();
    command(&mut host, "setTitle", json!({"state":1,"title":"changed"}));
    assert_eq!(rx.try_recv().unwrap()["data"]["title"], "zero");
    command(&mut host, "setState", json!({"state":1}));
    assert_eq!(rx.try_recv().unwrap()["data"]["title"], "changed");
    command(&mut host, "setTitle", json!({}));
    assert_eq!(rx.try_recv().unwrap()["data"]["title"], "one");
    command(
        &mut host,
        "setImage",
        json!({"image":"data:image/png;base64,YQ=="}),
    );
    assert_eq!(
        rx.try_recv().unwrap()["data"]["image"],
        "data:image/png;base64,YQ=="
    );
    command(&mut host, "showOk", json!({}));
    assert_eq!(rx.try_recv().unwrap()["data"]["kind"], "ok");
    command(&mut host, "showAlert", json!({}));
    assert_eq!(rx.try_recv().unwrap()["data"]["kind"], "error");
    assert!(
        host.plugin_command(
            "com.test",
            json!({"event":"setState","context":context(&host),"payload":{"state":99}})
        )
        .is_err()
    );
    assert!(
        host.plugin_command(
            "other.plugin",
            json!({"event":"setTitle","context":context(&host),"payload":{"title":"bad"}})
        )
        .is_err()
    );
}
#[test]
fn persisted_settings_survive_new_context_and_are_isolated() {
    let (_dir, mut host) = fixture();
    let _rx = register(&mut host, "phone");
    let (tx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", tx).unwrap();
    plugin.try_recv().unwrap();
    plugin.try_recv().unwrap();
    let old_context = context(&host);
    command(&mut host, "setSettings", json!({"count":42}));
    command(&mut host, "setGlobalSettings", json!({"theme":"dark"}));
    host.plugin_command(
        "com.test",
        json!({"event":"getSettings","context":context(&host),"id":"request-1"}),
    )
    .unwrap();
    let settings = plugin.try_recv().unwrap();
    assert_eq!(settings["payload"]["settings"]["count"], 42);
    assert_eq!(settings["id"], "request-1");
    host.plugin_command(
        "com.test",
        json!({"event":"getGlobalSettings","context":"com.test","id":"request-2"}),
    )
    .unwrap();
    let globals = plugin.try_recv().unwrap();
    assert_eq!(globals["payload"]["settings"]["theme"], "dark");
    assert_eq!(globals["id"], "request-2");
    let engine_id = host.store.engine_id.clone();
    host.store = Store::load(&host.store_path).unwrap();
    assert_eq!(host.store.engine_id, engine_id);
    host.remove_deck("phone", "session");
    let _rx2 = register(&mut host, "phone");
    assert_ne!(context(&host), old_context);
    assert_eq!(host.settings(&host.decks["phone"].slots[&0])["count"], 42);
    let _other = register(&mut host, "other");
    assert_eq!(host.settings(&host.decks["other"].slots[&0]), json!({}));
}
#[tokio::test]
async fn rejects_invalid_phone_requests_and_preserves_live_deck() {
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut identity = None;
    let registration = json!({"id":2,"type":"deck.register","params":{"geometry":{"rows":3,"columns":5,"dials":0,"strip":false},"posture":"flat"}});
    assert!(
        phone_message(
            &shared,
            &tx,
            "s",
            &mut identity,
            IpAddr::from([127, 0, 0, 1]),
            &registration
        )
        .await
        .is_err()
    );
    phone_message(&shared,&tx,"s",&mut identity, IpAddr::from([127, 0, 0, 1]),&json!({"id":1,"type":"hello","params":{"app":"test","version":"1","deviceId":"phone","deviceName":"Test"}})).await.unwrap();
    assert_eq!(rx.try_recv().unwrap()["id"], 1);
    phone_message(
        &shared,
        &tx,
        "s",
        &mut identity,
        IpAddr::from([127, 0, 0, 1]),
        &registration,
    )
    .await
    .unwrap();
    let mut invalid = registration.clone();
    invalid["params"]["geometry"]["columns"] = json!(0);
    assert!(
        phone_message(
            &shared,
            &tx,
            "s",
            &mut identity,
            IpAddr::from([127, 0, 0, 1]),
            &invalid
        )
        .await
        .is_err()
    );
    assert_eq!(shared.lock().await.decks["phone"].geometry.columns, 5);
}
#[test]
fn corrupt_store_and_bundle_escape_are_rejected() {
    let (dir, host) = fixture();
    fs::write(&host.store_path, "not json").unwrap();
    assert!(Store::load(&host.store_path).is_err());
    fs::write(&host.store_path, r#"{"engine_id":""}"#).unwrap();
    assert!(Store::load(&host.store_path).is_err());
    fs::write(dir.path().join("outside.png"), "private").unwrap();
    assert!(host.plugins[0].file("../outside.png").is_err());
    assert!(
        Geometry {
            rows: usize::MAX,
            columns: usize::MAX,
            dials: 0,
            strip: false
        }
        .validate()
        .is_err()
    );
}

#[tokio::test]
async fn phone_websocket_uses_v0_envelopes_and_snapshot_order() {
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    async fn receive(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        let message = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }
    ws.send(ClientMessage::Text(json!({"id":1,"type":"hello","params":{"app":"test","version":"1","deviceId":"wire-phone","deviceName":"Phone"}}).to_string().into())).await.unwrap();
    let hello = receive(&mut ws).await;
    assert_eq!(hello["id"], 1);
    assert_eq!(hello["ok"], true);
    ws.send(ClientMessage::Text(json!({"id":2,"type":"deck.register","params":{"geometry":{"rows":3,"columns":5,"dials":0,"strip":false},"posture":"flat"}}).to_string().into())).await.unwrap();
    assert_eq!(receive(&mut ws).await["id"], 2);
    let snapshot = receive(&mut ws).await;
    assert_eq!(snapshot["type"], "deck.snapshot");
    assert_eq!(snapshot["data"]["keys"].as_array().unwrap().len(), 15);
    ws.send(ClientMessage::Text(
        json!({"id":3,"type":"unknown","params":{}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let error = receive(&mut ws).await;
    assert_eq!(error["ok"], false);
    assert_eq!(error["id"], 3);
    ws.close(None).await.unwrap();
    server.abort();
}

fn visible(id: &str, position: usize, count: usize) -> Value {
    json!({"slotId":id,"position":position,"controller":"Keypad","action":"com.test.action","settings":{"count":count},"state":0})
}
fn show(host: &mut Host, tx: &host::Sender, slots: Value) -> Result<()> {
    host.show_slots(
        "phone",
        "session",
        "Phone",
        tx.clone(),
        &json!({"geometry":{"rows":3,"columns":5,"dials":0,"strip":false},"slots":slots}),
        json!(3),
    )
}
#[test]
fn relay_diff_is_atomic_retains_context_and_removes_old_slots() {
    let (_dir, mut host) = fixture();
    let (tx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", tx).unwrap();
    let (phone, mut rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("stable", 0, 5)])).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "deviceDidConnect");
    let appear = plugin.try_recv().unwrap();
    assert_eq!(appear["context"], "stable");
    assert_eq!(appear["payload"]["settings"]["count"], 5);
    assert_eq!(rx.try_recv().unwrap()["id"], 3);
    assert_eq!(rx.try_recv().unwrap()["type"], "slot.render");
    command(&mut host, "setTitle", json!({"title":"override"}));
    show(&mut host, &phone, json!([visible("stable", 0, 5)])).unwrap();
    assert!(
        plugin.try_recv().is_err(),
        "unchanged set must not churn plugin lifecycle"
    );
    assert_eq!(
        host.decks["phone"].slots[&0].visuals[0].title.as_deref(),
        Some("override")
    );
    show(&mut host, &phone, json!([visible("stable", 0, 7)])).unwrap();
    let settings = plugin.try_recv().unwrap();
    assert_eq!(settings["event"], "didReceiveSettings");
    assert_eq!(settings["payload"]["settings"]["count"], 7);
    for invalid in [
        json!([visible("a", 0, 0), visible("b", 0, 0)]),
        json!([visible("a", 0, 0), visible("a", 1, 0)]),
        json!([visible("bad", 999, 0)]),
        json!([{"slotId":"bad"}]),
    ] {
        assert!(show(&mut host, &phone, invalid).is_err());
        assert_eq!(context(&host), "stable");
        assert!(plugin.try_recv().is_err());
    }
    show(&mut host, &phone, json!([visible("stable", 4, 7)])).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "willDisappear");
    let moved = plugin.try_recv().unwrap();
    assert_eq!(moved["event"], "willAppear");
    assert_eq!(moved["payload"]["coordinates"]["column"], 4);
    host.slot_event("phone", "session", "stable", true).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "keyDown");
    assert!(host.slot_event("phone", "wrong", "stable", true).is_err());
    show(&mut host, &phone, json!([])).unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "willDisappear");
    assert!(host.slot_event("phone", "session", "stable", true).is_err());
}
#[test]
fn relay_settings_are_phone_owned_and_plugin_globals_still_persist() {
    let (_dir, mut host) = fixture();
    let (phone, mut rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("stable", 0, 5)])).unwrap();
    rx.try_recv().unwrap();
    rx.try_recv().unwrap();
    let (tx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", tx).unwrap();
    plugin.try_recv().unwrap();
    plugin.try_recv().unwrap();
    command(&mut host, "setSettings", json!({"count":6}));
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"type":"slot.settings","data":{"slotId":"stable","settings":{"count":6},"rev":1}})
    );
    command(&mut host, "setTitle", json!({"title":"6"}));
    let render = rx.try_recv().unwrap();
    assert_eq!(render["type"], "slot.render");
    assert_eq!(render["data"]["slotId"], "stable");
    assert_eq!(render["data"]["title"], "6");
    command(&mut host, "getSettings", json!({}));
    assert_eq!(
        plugin.try_recv().unwrap()["payload"]["settings"]["count"],
        6
    );
    command(&mut host, "setGlobalSettings", json!({"login":"test"}));
    let saved = Store::load(&host.store_path).unwrap();
    assert!(saved.instances.is_empty());
    assert_eq!(saved.globals["com.test"]["login"], "test");
    host.remove_deck("phone", "session");
    show(&mut host, &phone, json!([visible("stable", 0, 20)])).unwrap();
    assert_eq!(host.settings(&host.decks["phone"].slots[&0])["count"], 20);
}
#[test]
fn m1_and_m2_clients_coexist_and_relay_mode_cannot_be_downgraded() {
    let (_dir, mut host) = fixture();
    let _m1 = register(&mut host, "legacy");
    let (phone, _rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("stable", 0, 5)])).unwrap();
    assert!(!host.decks["legacy"].relay);
    assert!(host.decks["phone"].relay);
    assert!(
        host.register_deck(
            "phone",
            "session",
            "Phone",
            host.decks["phone"].geometry.clone(),
            phone.clone(),
            json!(4)
        )
        .is_err()
    );
    assert!(
        host.show_slots(
            "other",
            "s",
            "Phone",
            phone,
            &json!({"slots":[visible("stable",0,0)]}),
            json!(5)
        )
        .is_err()
    );
    assert_eq!(context(&host), "stable");
}
#[tokio::test]
async fn engine_info_envelope_actions_permissions_and_connection_changes() {
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut identity = Some(("phone".into(), "Phone".into()));
    phone_message(
        &shared,
        &tx,
        "s",
        &mut identity,
        IpAddr::from([127, 0, 0, 1]),
        &json!({"id":9,"type":"engine.info","params":{}}),
    )
    .await
    .unwrap();
    let response = rx.try_recv().unwrap();
    assert_eq!(response["id"], 9);
    assert_eq!(response["ok"], true);
    let info = &response["result"];
    assert_eq!(info["computerName"], "Test Mac");
    assert_eq!(info["os"], std::env::consts::OS);
    assert_eq!(info["plugins"][0]["actions"][0]["uuid"], "com.test.action");
    assert_eq!(info["plugins"][0]["connected"], false);
    assert!(info["permissions"]["accessibility"].is_boolean());
    assert_eq!(
        info["builtins"].as_array().unwrap().len(),
        crate::builtins::all().count()
    );
    let (plugin, _rx) = mpsc::unbounded_channel();
    shared
        .lock()
        .await
        .plugin_registered("com.test", plugin)
        .unwrap();
    assert_eq!(
        shared.lock().await.engine_info()["plugins"][0]["connected"],
        true
    );
    assert_ne!(shared.lock().await.engine_info(), *info);
}
#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "hangs in a headless macOS session (real CGEvent/Accessibility calls); on Linux CI every path fails without side effects"
)]
async fn builtins_reject_invalid_input_and_missing_permission_cleanly() {
    assert!(
        computer::execute(
            "com.duodeck.computer.open-link",
            &json!({"url":"file:///tmp/a"})
        )
        .await
        .is_err()
    );
    assert!(
        computer::execute("com.duodeck.computer.hotkey", &json!({"keyCode":999}))
            .await
            .is_err()
    );
    if !computer::accessibility() {
        let error = computer::execute(
            "com.duodeck.computer.paste",
            &json!({"text":"must not reach clipboard"}),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("Accessibility") || !cfg!(target_os = "macos"));
    }
    #[cfg(target_os = "macos")]
    assert!(computer::last_input_at().is_some());
}

#[tokio::test]
async fn builtin_failure_is_reported_to_its_slot() {
    let (_dir, mut host) = fixture();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut slot = visible("builtin", 0, 0);
    slot["action"] = json!("com.duodeck.computer.open-link");
    slot["settings"] = json!({"url":"file:///must-not-open"});
    show(&mut host, &tx, json!([slot])).unwrap();
    rx.try_recv().unwrap();
    rx.try_recv().unwrap();
    host.slot_event("phone", "session", "builtin", false)
        .unwrap();
    assert!(rx.try_recv().is_err(), "key up must not execute a built-in");
    host.slot_event("phone", "session", "builtin", true)
        .unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event["type"], "alert");
    assert_eq!(event["data"]["slotId"], "builtin");
    assert_eq!(event["data"]["kind"], "error");
    assert!(!event["data"]["message"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn engine_changed_is_emitted_over_websocket_on_plugin_connect_and_disconnect() {
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .route("/", get(plugin_upgrade))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut phone = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    phone.send(ClientMessage::Text(json!({"id":1,"type":"hello","params":{"app":"test","version":"1","deviceId":"p","deviceName":"Phone"}}).to_string().into())).await.unwrap();
    phone.next().await.unwrap().unwrap();
    phone
        .send(ClientMessage::Text(
            json!({"id":2,"type":"engine.info","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let baseline: Value =
        serde_json::from_str(phone.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(baseline["result"]["plugins"][0]["connected"], false);
    let mut plugin = connect_async(format!("ws://{address}/")).await.unwrap().0;
    plugin
        .send(ClientMessage::Text(
            json!({"event":"registerPlugin","uuid":install::issue_plugin_token("com.test")})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    for connected in [true, false] {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let event: Value =
                    serde_json::from_str(phone.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                if event["type"] == "engine.changed" {
                    assert_eq!(event["data"]["plugins"][0]["connected"], connected);
                    assert_eq!(event["data"]["computerName"], "Test Mac");
                    break;
                }
            }
        })
        .await
        .unwrap();
        if connected {
            plugin.close(None).await.unwrap();
        }
    }
    phone.close(None).await.unwrap();
    server.abort();
}

#[test]
fn encoders_have_independent_positions_and_validated_events_and_feedback() {
    let (dir, mut host) = fixture();
    let plugin = &mut host.plugins[0];
    plugin.manifest.actions[0]
        .controllers
        .push("Encoder".into());
    plugin.manifest.actions[0].encoder = json!({"layout":"$B1"});
    fs::write(
        dir.path().join("com.test.sdPlugin/layout.json"),
        json!({"id":"custom","items":[]}).to_string(),
    )
    .unwrap();
    let (tx, mut phone) = mpsc::unbounded_channel();
    let slots = json!([
        {"slotId":"key","position":0,"controller":"Keypad","action":"com.test.action","settings":{},"state":0},
        {"slotId":"dial","position":0,"controller":"Encoder","action":"com.test.action","settings":{"v":1},"state":0}
    ]);
    let params = json!({"geometry":{"rows":1,"columns":1,"dials":1,"strip":true},"slots":slots});
    host.show_slots("phone", "s", "Phone", tx.clone(), &params, json!(1))
        .unwrap();
    let (ptx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", ptx).unwrap();
    let events: Vec<_> = std::iter::from_fn(|| plugin.try_recv().ok()).collect();
    let dial = events.iter().find(|e| e["context"] == "dial").unwrap();
    assert_eq!(dial["payload"]["controller"], "Encoder");
    assert_eq!(dial["payload"]["coordinates"], json!({"row":0,"column":0}));
    host.dial_event(
        "phone",
        "s",
        "dial.rotate",
        &json!({"slotId":"dial","ticks":-2,"pressed":true}),
    )
    .unwrap();
    let event = plugin.try_recv().unwrap();
    assert_eq!(event["event"], "dialRotate");
    assert_eq!(event["payload"]["ticks"], -2);
    assert_eq!(event["payload"]["pressed"], true);
    host.dial_event(
        "phone",
        "s",
        "strip.touch",
        &json!({"slotId":"dial","x":100,"y":50,"long":true}),
    )
    .unwrap();
    let event = plugin.try_recv().unwrap();
    assert_eq!(event["payload"]["hold"], true);
    assert_eq!(event["payload"]["tapPos"], json!([100, 50]));
    for kind in ["dial.down", "dial.up"] {
        host.dial_event("phone", "s", kind, &json!({"slotId":"dial"}))
            .unwrap();
    }
    assert_eq!(plugin.try_recv().unwrap()["event"], "dialDown");
    assert_eq!(plugin.try_recv().unwrap()["event"], "dialUp");
    assert!(
        host.dial_event("phone", "wrong", "dial.down", &json!({"slotId":"dial"}))
            .is_err()
    );
    assert!(
        host.dial_event("phone", "s", "dial.down", &json!({"slotId":"key"}))
            .is_err()
    );
    assert!(host.slot_event("phone", "s", "dial", true).is_err());
    assert!(
        host.dial_event(
            "phone",
            "s",
            "dial.rotate",
            &json!({"slotId":"dial","ticks":1.5,"pressed":false})
        )
        .is_err()
    );
    assert!(
        host.dial_event(
            "phone",
            "s",
            "strip.touch",
            &json!({"slotId":"dial","x":200,"y":0,"long":false})
        )
        .is_err()
    );
    for layout in ["$X1", "$A0", "$A1", "$B1", "$B2", "$C1", "layout.json"] {
        host.plugin_command(
            "com.test",
            json!({"event":"setFeedbackLayout","context":"dial","payload":{"layout":layout}}),
        )
        .unwrap();
    }
    host.plugin_command("com.test", json!({"event":"setFeedback","context":"dial","payload":{"title":"Volume","indicator":{"value":7,"bar_fill_c":"red"}}})).unwrap();
    host.plugin_command(
        "com.test",
        json!({"event":"setFeedback","context":"dial","payload":{"indicator":{"value":8}}}),
    )
    .unwrap();
    host.plugin_command(
        "com.test",
        json!({"event":"setFeedback","context":"dial","payload":{"indicator":8}}),
    )
    .unwrap();
    host.plugin_command(
        "com.test",
        json!({"event":"setTriggerDescription","context":"dial","payload":{"rotate":"Volume"}}),
    )
    .unwrap();
    let events: Vec<_> = std::iter::from_fn(|| phone.try_recv().ok()).collect();
    let render = events.last().unwrap();
    assert_eq!(render["type"], "dial.render");
    assert_eq!(render["data"]["layout"]["id"], "custom");
    assert_eq!(render["data"]["values"]["title"], "Volume");
    assert_eq!(render["data"]["values"]["indicator"]["bar_fill_c"], "red");
    host.show_slots("phone", "s", "Phone", tx, &params, json!(2))
        .unwrap();
    let events: Vec<_> = std::iter::from_fn(|| phone.try_recv().ok()).collect();
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "dial.render" && e["data"]["values"]["indicator"]["value"] == 8)
    );
    assert!(
        host.plugin_command(
            "other",
            json!({"event":"setFeedback","context":"dial","payload":{}})
        )
        .is_err()
    );
    assert!(host.plugin_command("com.test",json!({"event":"setFeedbackLayout","context":"dial","payload":{"layout":"../settings.json"}})).is_err());
}

#[tokio::test]
async fn inspectors_scope_settings_messages_assets_and_revocation() {
    let (dir, mut host) = fixture();
    let plugin = &mut host.plugins[0];
    plugin.manifest.property_inspector_path = Some("pi.html".into());
    fs::write(
        dir.path().join("com.test.sdPlugin/pi.html"),
        "<!doctype html><html><head></head><body>PI</body></html>",
    )
    .unwrap();
    let (tx, mut phone) = mpsc::unbounded_channel();
    let params = json!({"slots":[{"slotId":"pi-slot","position":0,"controller":"Keypad","action":"com.test.action","settings":{"count":1},"state":0}]});
    host.show_slots("phone", "s", "Phone", tx.clone(), &params, json!(1))
        .unwrap();
    let (ptx, mut plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", ptx).unwrap();
    while plugin.try_recv().is_ok() {}
    let url = host
        .inspector_open("phone", "s", "pi-slot", "http://192.168.1.2:7878")
        .unwrap();
    assert!(url.starts_with("http://192.168.1.2:7878/inspector/"));
    let token = url.split('/').nth(4).unwrap().to_owned();
    assert!(host.inspector_valid(&token));
    assert!(
        host.inspector_open("phone", "wrong", "pi-slot", "http://host")
            .is_err()
    );
    let (itx, mut inspector) = mpsc::unbounded_channel();
    host.inspector_command(
        &token,
        json!({"event":"getSettings","context":token,"id":"read"}),
        &itx,
    )
    .unwrap();
    let settings = inspector.try_recv().unwrap();
    assert_eq!(settings["payload"]["settings"]["count"], 1);
    assert_eq!(settings["id"], "read");
    host.inspector_command(
        &token,
        json!({"event":"setSettings","context":token,"payload":{"count":9}}),
        &itx,
    )
    .unwrap();
    assert_eq!(plugin.try_recv().unwrap()["event"], "didReceiveSettings");
    let phone_events: Vec<_> = std::iter::from_fn(|| phone.try_recv().ok()).collect();
    assert!(
        phone_events
            .iter()
            .any(|e| e["type"] == "slot.settings" && e["data"]["settings"] == json!({"count":9}))
    );
    assert!(host.store.instances.is_empty());
    host.inspector_command(
        &token,
        json!({"event":"sendToPlugin","context":token,"action":"fake","payload":{"hi":true}}),
        &itx,
    )
    .unwrap();
    let event = plugin.try_recv().unwrap();
    assert_eq!(event["context"], "pi-slot");
    assert_eq!(event["action"], "com.test.action");
    assert!(
        host.inspector_command(
            &token,
            json!({"event":"setSettings","context":"another-slot","payload":{}}),
            &itx
        )
        .is_err()
    );
    let expired_url = host
        .inspector_open("phone", "s", "pi-slot", "http://host")
        .unwrap();
    let expired_token = expired_url.split('/').nth(4).unwrap();
    host.inspectors.get_mut(expired_token).unwrap().expires =
        std::time::Instant::now() - std::time::Duration::from_secs(1);
    assert!(!host.inspector_valid(expired_token));
    assert!(
        host.inspector_command(expired_token, json!({"event":"getSettings"}), &itx)
            .is_err()
    );
    let shared = Arc::new(Mutex::new(host));
    let result = inspector::asset(
        State(shared.clone()),
        axum::extract::Path((token.clone(), "pi.html".into())),
    )
    .await;
    assert_eq!(result.status(), 200);
    let bytes = axum::body::to_bytes(result.into_body(), 10000)
        .await
        .unwrap();
    assert!(
        String::from_utf8(bytes.to_vec())
            .unwrap()
            .contains("__duodeck.js")
    );
    let result = inspector::asset(
        State(shared.clone()),
        axum::extract::Path((token.clone(), "../settings.json".into())),
    )
    .await;
    assert_eq!(result.status(), 404);
    let result = inspector::asset(
        State(shared.clone()),
        axum::extract::Path(("invalid".into(), "pi.html".into())),
    )
    .await;
    assert_eq!(result.status(), 401);
    let mut host = shared.lock().await;
    host.show_slots(
        "phone",
        "s",
        "Phone",
        tx.clone(),
        &json!({"slots":[]}),
        json!(2),
    )
    .unwrap();
    assert!(!host.inspector_valid(&token));
    host.show_slots("phone", "s", "Phone", tx, &params, json!(3))
        .unwrap();
    assert!(
        !host.inspector_valid(&token),
        "hidden tokens must not revive"
    );
}

#[tokio::test]
async fn pairing_is_required_before_any_phone_operation() {
    let (_dir, mut h) = fixture();
    h.security.insecure_fixture = false;
    let code = h.security.pair();
    let shared = Arc::new(Mutex::new(h));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut identity = None;
    let hello = json!({"id":1,"type":"hello","params":{"app":"test","version":"1","deviceId":"secure","deviceName":"Phone","token":"wrong"}});
    assert!(
        phone_message(
            &shared,
            &tx,
            "secure-session",
            &mut identity,
            IpAddr::from([127, 0, 0, 1]),
            &hello
        )
        .await
        .is_err()
    );
    assert!(identity.is_none());
    assert!(
        phone_message(
            &shared,
            &tx,
            "secure-session",
            &mut identity,
            IpAddr::from([127, 0, 0, 1]),
            &json!({"id":2,"type":"device.list"})
        )
        .await
        .is_err()
    );
    phone_message(&shared, &tx, "secure-session", &mut identity, IpAddr::from([127, 0, 0, 1]), &json!({"id":3,"type":"pair.claim","params":{"code":code,"deviceId":"secure","deviceName":"Phone"}})).await.unwrap();
    let token = rx.try_recv().unwrap()["result"]["token"].clone();
    let mut hello = hello;
    hello["params"]["token"] = token;
    phone_message(
        &shared,
        &tx,
        "secure-session",
        &mut identity,
        IpAddr::from([127, 0, 0, 1]),
        &hello,
    )
    .await
    .unwrap();
    shared.lock().await.security.revoke("secure").unwrap();
    assert!(
        phone_message(
            &shared,
            &tx,
            "secure-session",
            &mut identity,
            IpAddr::from([127, 0, 0, 1]),
            &json!({"id":4,"type":"engine.info"})
        )
        .await
        .is_err()
    );
}

fn rewrite_plugin(dir: &tempfile::TempDir, actions: Value) -> Plugin {
    let root = dir.path().join("com.test.sdPlugin");
    fs::write(root.join("manifest.json"), json!({"UUID":"com.test","Version":"2.0.0","Nodejs":{"Version":"24"},"CodePath":"plugin.js","Actions":actions}).to_string()).unwrap();
    Plugin::discover_one(&root).unwrap()
}

#[test]
fn removing_a_plugin_drops_its_slots_and_a_stale_profile_does_not_panic() {
    let (dir, mut host) = fixture();
    let (tx, _rx) = mpsc::unbounded_channel();
    show(&mut host, &tx, json!([visible("a", 0, 1)])).unwrap();
    let mut phone = register(&mut host, "legacy");
    assert!(host.decks["legacy"].slots.contains_key(&0));
    host.remove_plugin("com.test").unwrap();
    assert!(
        host.decks.values().all(|d| d.slots.is_empty()),
        "slots of the removed plugin must go"
    );
    // profile.keys still names the removed plugin's action: connecting a new phone must not panic.
    let (tx2, _rx2) = mpsc::unbounded_channel();
    host.register_deck(
        "fresh",
        "s2",
        "Phone",
        Geometry {
            rows: 3,
            columns: 5,
            dials: 0,
            strip: false,
        },
        tx2,
        json!(4),
    )
    .unwrap();
    assert!(host.decks["fresh"].slots.is_empty());
    let _ = (&mut phone, dir);
}

#[test]
fn updating_a_plugin_that_drops_an_action_or_changes_state_count_is_safe() {
    let (dir, mut host) = fixture();
    let (tx, mut rx) = mpsc::unbounded_channel();
    show(&mut host, &tx, json!([visible("a", 0, 1)])).unwrap();
    host.show_slots("phone", "session", "Phone", tx.clone(), &json!({"slots":[{"slotId":"a","position":0,"controller":"Keypad","action":"com.test.action","settings":{},"state":1}]}), json!(5)).unwrap();
    assert_eq!(host.decks["phone"].slots[&0].state, 1);
    // Update keeps the action but now has ONE state.
    host.add_plugin(rewrite_plugin(
        &dir,
        json!([{"UUID":"com.test.action","States":[{"Title":"only"}]}]),
    ));
    let slot = &host.decks["phone"].slots[&0];
    assert_eq!(slot.state, 0);
    assert_eq!(slot.visuals.len(), 1);
    // Re-sending the same slot at state 0 and rendering must not index out of range.
    show(&mut host, &tx, json!([visible("a", 0, 1)])).unwrap();
    while rx.try_recv().is_ok() {}
    // Update drops the action: the slot goes and opening its inspector is an error, not a panic.
    host.add_plugin(rewrite_plugin(
        &dir,
        json!([{"UUID":"com.test.other","States":[{"Title":"x"}]}]),
    ));
    assert!(host.decks["phone"].slots.is_empty());
    let err = host
        .inspector_open("phone", "session", "a", "http://x")
        .unwrap_err();
    assert!(format!("{err:#}").contains("unknown slotId"));
}

#[test]
fn stale_visuals_with_a_different_state_count_are_not_carried_over() {
    let (dir, mut host) = fixture();
    let (tx, _rx) = mpsc::unbounded_channel();
    show(&mut host, &tx, json!([visible("a", 0, 1)])).unwrap();
    assert_eq!(host.decks["phone"].slots[&0].visuals.len(), 2);
    // The plugin is replaced behind the host's back (no reconcile), then the phone re-sends the layout.
    host.plugins = vec![rewrite_plugin(
        &dir,
        json!([{"UUID":"com.test.action","States":[{"Title":"only"}]}]),
    )];
    show(&mut host, &tx, json!([visible("a", 0, 1)])).unwrap();
    let slot = &host.decks["phone"].slots[&0];
    assert!(slot.state < slot.visuals.len());
}

#[cfg(unix)]
#[test]
fn settings_json_is_private_and_atomic() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, mut host) = fixture();
    host.store
        .instances
        .insert("k".into(), json!({"token":"secret"}));
    host.store.save(&host.store_path).unwrap();
    let mode = fs::metadata(&host.store_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let leftovers = fs::read_dir(host.store_path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn a_stale_settings_echo_does_not_roll_back_a_newer_plugin_write() {
    let (_dir, mut host) = fixture();
    let (tx, _plugin) = mpsc::unbounded_channel();
    host.plugin_registered("com.test", tx).unwrap();
    let (phone, mut rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("s", 0, 0)])).unwrap();
    let ctx = "s".to_string();
    host.plugin_command(
        "com.test",
        json!({"event":"setSettings","context":ctx,"payload":{"count":1}}),
    )
    .unwrap();
    host.plugin_command(
        "com.test",
        json!({"event":"setSettings","context":ctx,"payload":{"count":2}}),
    )
    .unwrap();
    let mut revs = vec![];
    while let Ok(m) = rx.try_recv() {
        if m["type"] == "slot.settings" {
            revs.push(m["data"]["rev"].as_u64().unwrap());
        }
    }
    assert_eq!(revs, vec![1, 2]);
    // The phone echoes S1 (rev 1) after the engine is already at S2.
    let mut echo = visible("s", 0, 1);
    echo["rev"] = json!(1);
    show(&mut host, &phone, json!([echo])).unwrap();
    assert_eq!(
        host.decks["phone"].slots[&0].phone_settings,
        Some(json!({"count":2}))
    );
    // The up-to-date echo and a genuine phone edit (same rev) are both accepted.
    let mut edit = visible("s", 0, 9);
    edit["rev"] = json!(2);
    show(&mut host, &phone, json!([edit])).unwrap();
    assert_eq!(
        host.decks["phone"].slots[&0].phone_settings,
        Some(json!({"count":9}))
    );
}

#[test]
fn a_new_session_for_the_same_device_takes_over_and_closes_the_dead_one() {
    let (_dir, mut host) = fixture();
    let geometry = || Geometry {
        rows: 3,
        columns: 5,
        dials: 0,
        strip: false,
    };
    let (dead, mut dead_rx) = mpsc::unbounded_channel();
    host.register_deck("phone", "old", "Phone", geometry(), dead, json!(1))
        .unwrap();
    let (fresh, mut fresh_rx) = mpsc::unbounded_channel();
    host.register_deck("phone", "new", "Phone", geometry(), fresh, json!(2))
        .unwrap();
    assert_eq!(host.decks["phone"].session, "new");
    let mut closed = false;
    while let Ok(m) = dead_rx.try_recv() {
        closed |= m["type"] == host::CLOSE_SIGNAL;
    }
    assert!(closed, "the old session is told to close");
    assert!(fresh_rx.try_recv().is_ok());
    // The dead session's late events and cleanup cannot touch the new deck.
    assert!(host.key_event("phone", "old", 0, true).is_err());
    host.remove_deck("phone", "old");
    assert_eq!(host.decks["phone"].session, "new");
    // slots.show from a newer session takes over too.
    let (third, _rx) = mpsc::unbounded_channel();
    host.show_slots(
        "phone",
        "third",
        "Phone",
        third,
        &json!({"geometry":{"rows":3,"columns":5,"dials":0,"strip":false},"slots":[]}),
        json!(3),
    )
    .unwrap();
    assert_eq!(host.decks["phone"].session, "third");
}

#[tokio::test]
async fn a_silent_phone_socket_is_dropped_by_the_idle_timeout() {
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade_short_idle))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    ws.send(ClientMessage::Text(json!({"id":1,"type":"hello","params":{"app":"t","version":"1","deviceId":"idle","deviceName":"P"}}).to_string().into())).await.unwrap();
    ws.next().await.unwrap().unwrap();
    // Pings keep it alive past the 600 ms timeout...
    for _ in 0..4 {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        ws.send(ClientMessage::Ping(vec![].into())).await.unwrap();
    }
    // ...silence ends it.
    let end = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) | Some(Ok(ClientMessage::Close(_))) => break,
                _ => {}
            }
        }
    })
    .await;
    assert!(end.is_ok(), "idle socket must be closed");
    server.abort();
}

#[tokio::test]
async fn plugin_socket_rejects_browser_origins_and_the_public_manifest_uuid() {
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as ClientMessage, client::IntoClientRequest},
    };
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/", get(plugin_upgrade))
        .with_state(shared.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let token = install::issue_plugin_token("com.test");
    // A web page (always sends Origin) cannot connect, even with a valid token.
    let mut request = format!("ws://{address}/").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    assert!(connect_async(request).await.is_err());
    // The manifest UUID alone does not register.
    let mut ws = connect_async(format!("ws://{address}/")).await.unwrap().0;
    ws.send(ClientMessage::Text(
        json!({"event":"registerPlugin","uuid":"com.test"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!shared.lock().await.connections.contains_key("com.test"));
    // The launch token does.
    let mut ok = connect_async(format!("ws://{address}/")).await.unwrap().0;
    ok.send(ClientMessage::Text(
        json!({"event":"registerPlugin","uuid":token})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(shared.lock().await.connections.contains_key("com.test"));
    let _ = ws.close(None).await;
    server.abort();
}

#[tokio::test]
async fn phone_socket_accepts_large_authenticated_messages() {
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    ws.send(ClientMessage::Text(json!({"id":1,"type":"hello","params":{"app":"t","version":"1","deviceId":"big","deviceName":"P"}}).to_string().into())).await.unwrap();
    ws.next().await.unwrap().unwrap();
    eprintln!("A hello ok");
    let blob = "x".repeat(200 * 1024);
    ws.send(ClientMessage::Text(json!({"id":2,"type":"slots.show","params":{"geometry":{"rows":3,"columns":5,"dials":0,"strip":false},"slots":[{"slotId":"a","position":0,"controller":"Keypad","action":"com.test.action","settings":{"blob":blob},"state":0}]}}).to_string().into())).await.unwrap();
    eprintln!("B sent");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
        .await
        .expect("no reply to slots.show")
        .unwrap()
        .unwrap();
    let reply: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["ok"], true);
    server.abort();
}

#[test]
fn engine_info_icons_prefer_2x_png_and_carry_a_plugin_icon() {
    let (dir, _host) = fixture();
    let root = dir.path().join("com.icons.sdPlugin");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("plugin.js"), "").unwrap();
    for (name, bytes) in [
        ("action.png", &b"small"[..]),
        ("action@2x.png", &b"retina"[..]),
        ("key.png", &b"keyimage"[..]),
        ("plugin.png", &b"plugin"[..]),
    ] {
        fs::write(root.join(name), bytes).unwrap();
    }
    fs::write(root.join("huge.png"), vec![0u8; 300 * 1024]).unwrap();
    fs::write(root.join("manifest.json"), json!({"UUID":"com.icons","Version":"1.0.0","Icon":"plugin","Nodejs":{"Version":"24"},"CodePath":"plugin.js","Actions":[
        {"UUID":"com.icons.a","Name":"A","Icon":"action","States":[{"Image":"key"}]},
        {"UUID":"com.icons.b","Name":"B","Icon":"missing","States":[{"Image":"key"}]},
        {"UUID":"com.icons.c","Name":"C","Icon":"huge","States":[]}]}).to_string()).unwrap();
    let plugin = Plugin::discover_one(&root).unwrap();
    let b64 = |bytes: &[u8]| {
        use base64::Engine as _;
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    };
    assert_eq!(plugin.plugin_icon().unwrap(), b64(b"plugin"));
    let [a, b, c] = &plugin.manifest.actions[..] else {
        panic!()
    };
    // @2x wins over the 1x file; a missing Icon falls back to the key image; an oversized one is dropped.
    assert_eq!(plugin.action_icon(a).unwrap(), b64(b"retina"));
    assert_eq!(plugin.key_image(a).unwrap(), b64(b"keyimage"));
    assert_eq!(plugin.action_icon(b).unwrap(), b64(b"keyimage"));
    assert!(plugin.action_icon(c).is_none());
    // Path traversal stays contained.
    assert!(plugin.image("../manifest").is_none());
}

#[test]
fn a_rejected_slots_show_keeps_the_deck_and_partial_mode_reports_the_bad_slots() {
    let (_dir, mut host) = fixture();
    let (tx, mut phone) = mpsc::unbounded_channel();
    let slot = |id: &str, position: usize, action: &str| json!({"slotId":id,"position":position,"controller":"Keypad","action":action,"settings":{},"state":0});
    let geometry = json!({"rows":3,"columns":4,"dials":0,"strip":false});
    let good = json!({"geometry":geometry,"slots":[slot("a",0,"com.test.action")]});
    host.show_slots("phone", "s", "Phone", tx.clone(), &good, json!(1))
        .unwrap();
    assert_eq!(phone.try_recv().unwrap()["result"]["slots"], 1);
    while phone.try_recv().is_ok() {}
    // Strict (default): one unknown action refuses the whole replacement and the live deck stays.
    let mixed = json!({"geometry":geometry,"slots":[
        slot("a",0,"com.test.action"), slot("b",1,"com.nobody.action"), slot("c",99,"com.test.action")]});
    assert!(
        host.show_slots("phone", "s", "Phone", tx.clone(), &mixed, json!(2))
            .is_err()
    );
    assert_eq!(host.decks["phone"].slots.len(), 1);
    // Partial: the valid slot is shown, the others come back with the reason.
    let mut partial = mixed.clone();
    partial["partial"] = json!(true);
    host.show_slots("phone", "s", "Phone", tx, &partial, json!(3))
        .unwrap();
    let reply = phone.try_recv().unwrap();
    assert_eq!(reply["result"]["slots"], 1);
    let rejected = reply["result"]["rejected"].as_array().unwrap();
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected[0]["slotId"], "b");
    assert!(
        rejected[0]["message"]
            .as_str()
            .unwrap()
            .contains("not installed")
    );
    assert_eq!(rejected[1]["slotId"], "c");
}

/// Confirmation-code pairing over real sockets, through a relay that presents its own certificate. The
/// phone binds the certificate it saw (the relay's), the engine its own: the tags never verify, nothing is
/// issued, and the code never crosses the wire. The same phone talking to the engine directly pairs and
/// its token opens a session.
#[tokio::test]
async fn code_pairing_through_a_relay_with_another_certificate_fails() {
    use crate::cpace::{self, tests::Initiator};
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    use tokio_tungstenite::{accept_async, connect_async, tungstenite::Message as ClientMessage};
    type Socket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    async fn call(ws: &mut Socket, id: u64, kind: &str, params: Value) -> Value {
        let message = json!({"id":id,"type":kind,"params":params}).to_string();
        ws.send(ClientMessage::Text(message.into())).await.unwrap();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let reply: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if reply["id"] == id {
                return reply;
            }
        }
    }
    let own = [0xab; 32];
    let relay_cert = [0x11; 32];
    let (_dir, mut host) = fixture();
    host.security.insecure_fixture = false;
    host.security.set_fingerprint(&hex::encode(own)).unwrap();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // The relay forwards every frame both ways and keeps a copy.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = relay_listener.local_addr().unwrap();
    let log = seen.clone();
    let relay_task = tokio::spawn(async move {
        loop {
            let (stream, _) = relay_listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let phone = accept_async(stream).await.unwrap();
                let upstream = connect_async(format!("ws://{engine}/v0")).await.unwrap().0;
                let (mut phone_tx, mut phone_rx) = phone.split();
                let (mut up_tx, mut up_rx) = upstream.split();
                let up_log = log.clone();
                let to_engine = async move {
                    while let Some(Ok(m)) = phone_rx.next().await {
                        up_log
                            .lock()
                            .unwrap()
                            .push(m.to_text().unwrap_or("").to_owned());
                        if up_tx.send(m).await.is_err() {
                            break;
                        }
                    }
                };
                let to_phone = async move {
                    while let Some(Ok(m)) = up_rx.next().await {
                        log.lock()
                            .unwrap()
                            .push(m.to_text().unwrap_or("").to_owned());
                        if phone_tx.send(m).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::join!(to_engine, to_phone);
            });
        }
    });
    let code_shown_on_mac = |shared: Arc<Mutex<Host>>| async move {
        let pending = shared.lock().await.security.pending_list();
        pending[0]["code"].as_str().unwrap().to_owned()
    };
    // The phone pairs by code with whoever is at `address`, binding the certificate it `saw`.
    let pair = |address: SocketAddr, saw: [u8; 32], shared: Arc<Mutex<Host>>| async move {
        let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
        let asked = call(
            &mut ws,
            1,
            "pair.request",
            json!({"deviceName":"Duo","deviceId":"duo"}),
        )
        .await;
        let request = asked["result"]["requestId"].as_str().unwrap().to_owned();
        let code = code_shown_on_mac(shared).await; // the person reads it off the Mac
        let a = Initiator::start(
            code.as_bytes(),
            &cpace::pairing_ci(&saw, "duo"),
            request.as_bytes(),
            b"Duo",
            cpace::sample_scalar(),
        );
        let reply = call(&mut ws, 2, "pair.confirm", json!({"requestId":request,"deviceId":"duo","deviceName":"Duo","cpace":{"ya":B64.encode(a.ya)}})).await;
        assert_eq!(reply["ok"], true, "{reply}");
        let yb = B64
            .decode(reply["result"]["cpace"]["yb"].as_str().unwrap())
            .unwrap();
        let tag = B64
            .decode(reply["result"]["cpace"]["tag"].as_str().unwrap())
            .unwrap();
        let Some(keys) = a.finish(&yb, &tag) else {
            return (ws, code, None);
        };
        let done = call(
            &mut ws,
            3,
            "pair.finish",
            json!({"requestId":request,"deviceId":"duo","cpace":{"tag":B64.encode(a.tag(&keys))}}),
        )
        .await;
        let sealed = B64
            .decode(done["result"]["cpace"]["token"].as_str().unwrap())
            .unwrap();
        let token = String::from_utf8(keys.open(b"duo", &sealed).unwrap()).unwrap();
        (ws, code, Some(token))
    };
    let (_ws, code, token) = pair(relay, relay_cert, shared.clone()).await;
    assert!(token.is_none(), "the phone must refuse the engine's tag");
    assert!(
        shared.lock().await.security.list()["devices"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let carried = seen.lock().unwrap().join("\n");
    assert!(carried.contains("pair.confirm"));
    assert!(
        !carried.contains(&format!("\"{code}\"")),
        "the code must never cross the wire"
    );
    assert!(!carried.contains("\"token\""));
    // Directly, on the engine's own certificate, the same phone pairs and the token opens a session.
    let (mut ws, _, token) = pair(engine, own, shared.clone()).await;
    let token = token.expect("pairs on the real certificate");
    let hello = call(
        &mut ws,
        4,
        "hello",
        json!({"app":"test","version":"1","deviceId":"duo","deviceName":"Duo","token":token}),
    )
    .await;
    assert_eq!(hello["ok"], true, "{hello}");
    relay_task.abort();
    server.abort();
}

#[test]
fn first_party_dials_and_keys_are_sampled_only_while_visible() {
    use crate::knobs::{Kind, Reading};
    let (_dir, mut host) = fixture();
    let info = host.engine_info();
    let controllers = |suffix: &str| {
        info["builtins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["uuid"] == format!("com.duodeck.computer.{suffix}"))
            .unwrap()["controllers"]
            .clone()
    };
    // Volume and brightness sit on both controllers; scrub stays a dial.
    assert_eq!(controllers("volume"), json!(["Encoder", "Keypad"]));
    assert_eq!(controllers("brightness"), json!(["Encoder", "Keypad"]));
    assert_eq!(controllers("scrub"), json!(["Encoder"]));
    assert_eq!(controllers("media"), json!(["Keypad"]));
    assert_eq!(controllers("appearance"), json!(["Keypad"]));
    assert_eq!(controllers("screen"), json!(["Keypad"]));
    let (tx, mut phone) = mpsc::unbounded_channel();
    let geometry = json!({"rows":1,"columns":1,"dials":4,"strip":true});
    let place = |controller: &str, action: &str| json!({"geometry":geometry,"slots":[{"slotId":"d","position":0,"controller":controller,"action":format!("com.duodeck.computer.{action}"),"settings":{},"state":0}]});
    // A dial-only action on a key, and a key action on a dial, are refused.
    assert!(
        host.show_slots(
            "phone",
            "s",
            "Phone",
            tx.clone(),
            &place("Keypad", "scrub"),
            json!(1)
        )
        .is_err()
    );
    assert!(
        host.show_slots(
            "phone",
            "s",
            "Phone",
            tx.clone(),
            &place("Encoder", "open-link"),
            json!(1)
        )
        .is_err()
    );
    assert!(host.visible_knobs().is_empty());

    host.show_slots(
        "phone",
        "s",
        "Phone",
        tx.clone(),
        &place("Encoder", "volume"),
        json!(2),
    )
    .unwrap();
    let frames: Vec<_> = std::iter::from_fn(|| phone.try_recv().ok()).collect();
    let render = frames.iter().find(|f| f["type"] == "dial.render").unwrap();
    assert_eq!(render["data"]["values"]["title"], "Volume");
    assert_eq!(render["data"]["triggerDescription"]["push"], "Mute");
    assert!(render["data"].get("level").is_none());
    assert_eq!(
        host.visible_knobs(),
        vec![("phone".to_string(), 256, Kind::Volume)]
    );

    // A reading is sent once with its level; the same reading again sends nothing.
    let reading = Reading {
        value: "50%".into(),
        level: Some(0.5),
    };
    host.apply_reading("phone", 256, Kind::Volume, &reading);
    let sent = phone.try_recv().unwrap();
    assert_eq!(sent["data"]["level"], 0.5);
    assert_eq!(sent["data"]["values"]["value"], "50%");
    host.apply_reading("phone", 256, Kind::Volume, &reading);
    assert!(phone.try_recv().is_err());
    // A repeated slots.show keeps the last value; a rotate on the wrong event type is not an error.
    host.dial_event("phone", "s", "dial.up", &json!({"slotId":"d"}))
        .unwrap();
    assert!(
        host.dial_event(
            "phone",
            "s",
            "dial.rotate",
            &json!({"slotId":"d","ticks":"x","pressed":false})
        )
        .is_err()
    );

    // Hidden: nothing left to sample.
    host.show_slots(
        "phone",
        "s",
        "Phone",
        tx,
        &json!({"geometry":geometry,"slots":[]}),
        json!(3),
    )
    .unwrap();
    assert!(host.visible_knobs().is_empty());
}

struct FakeSource {
    cpu_reads: std::sync::atomic::AtomicU32,
    player_reads: std::sync::atomic::AtomicU32,
}
impl crate::tiles::Source for FakeSource {
    fn cpu_ticks(&self) -> Option<crate::tiles::Ticks> {
        // every read: 50 busy and 50 idle ticks more, so the busy share is 50 %
        let n = self
            .cpu_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        Some([50 * n, 0, 50 * n, 0])
    }
    fn now_playing(&self) -> crate::tiles::Fut<Option<crate::tiles::Track>> {
        self.player_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            crate::tiles::parse_track(
                r#"{"player":"Music","title":"Song","artist":"A","album":"B","position":10,"duration":200,"playing":true,"trackId":"1"}"#,
            )
        })
    }
    fn artwork(&self, _: &crate::tiles::Track) -> crate::tiles::Fut<Option<String>> {
        Box::pin(async { Some("data:image/png;base64,AA==".to_owned()) })
    }
}

struct AppearanceSource {
    dark: std::sync::atomic::AtomicBool,
    reads: std::sync::atomic::AtomicU32,
}
impl crate::tiles::Source for AppearanceSource {
    fn cpu_ticks(&self) -> Option<crate::tiles::Ticks> {
        None
    }
    fn now_playing(&self) -> crate::tiles::Fut<Option<crate::tiles::Track>> {
        Box::pin(async { None::<crate::tiles::Track> })
    }
    fn artwork(&self, _: &crate::tiles::Track) -> crate::tiles::Fut<Option<String>> {
        Box::pin(async { None::<String> })
    }
    fn appearance(&self) -> crate::tiles::Fut<bool> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dark = self.dark.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { dark })
    }
}

#[tokio::test]
async fn appearance_tile_shows_the_mode_and_updates_only_while_visible() {
    use std::{sync::atomic::Ordering::SeqCst, time::Duration};
    let (_dir, host) = fixture();
    let shared = Arc::new(tokio::sync::Mutex::new(host));
    let source = Arc::new(AppearanceSource {
        dark: false.into(),
        reads: 0.into(),
    });
    let task = tokio::spawn(crate::tiles::run(
        shared.clone(),
        source.clone(),
        crate::tiles::Timing {
            period: Duration::from_millis(40),
            settle: Duration::ZERO,
        },
    ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut slot = visible("look", 0, 0);
    slot["action"] = json!("com.duodeck.computer.appearance");
    // Nothing visible: the mode is never read, however long we wait.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(source.reads.load(SeqCst), 0);
    show(&mut *shared.lock().await, &tx, json!([slot])).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    // Waits for the next appearance value and asserts it is the wanted mode (light or dark).
    async fn until_mode(
        rx: &mut mpsc::UnboundedReceiver<Value>,
        wanted: &str,
        deadline: tokio::time::Instant,
    ) {
        loop {
            let msg = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("no value rendered")
                .unwrap();
            if msg["type"] == "slot.render" && msg["data"]["value"].is_object() {
                assert_eq!(msg["data"]["value"]["kind"], "appearance");
                if msg["data"]["value"]["mode"] == wanted {
                    return;
                }
            }
        }
    }
    // The face starts at the Mac's current mode, here light.
    until_mode(&mut rx, "light", deadline).await;
    // The mode is changed on the Mac: the next render says dark.
    source.dark.store(true, SeqCst);
    until_mode(&mut rx, "dark", deadline).await;
    // An unchanged mode is not re-sent.
    tokio::time::sleep(Duration::from_millis(150)).await;
    while let Ok(msg) = rx.try_recv() {
        assert!(
            !msg["data"]["value"].is_object(),
            "unchanged appearance re-rendered: {msg}"
        );
    }
    // Hidden: nothing left to sample.
    show(&mut *shared.lock().await, &tx, json!([])).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let reads = source.reads.load(SeqCst);
    assert!(reads > 0, "the mode was sampled while visible");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(source.reads.load(SeqCst), reads);
    task.abort();
}

#[tokio::test]
async fn tile_slots_render_live_values_only_while_shown() {
    use std::{sync::atomic::Ordering::SeqCst, time::Duration};
    let (_dir, host) = fixture();
    let shared = Arc::new(tokio::sync::Mutex::new(host));
    let source = Arc::new(FakeSource {
        cpu_reads: 0.into(),
        player_reads: 0.into(),
    });
    let task = tokio::spawn(crate::tiles::run(
        shared.clone(),
        source.clone(),
        crate::tiles::Timing {
            period: Duration::from_millis(40),
            settle: Duration::ZERO,
        },
    ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let tile = |id: &str, position: usize, action: &str| {
        let mut slot = visible(id, position, 0);
        slot["action"] = json!(format!("com.duodeck.computer.{action}"));
        slot
    };
    // Nothing visible: nothing sampled, however long we wait.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(source.cpu_reads.load(SeqCst), 0);
    show(
        &mut *shared.lock().await,
        &tx,
        json!([tile("cpu", 0, "cpu"), tile("np", 1, "now-playing")]),
    )
    .unwrap();
    let mut cpu = None;
    let mut now_playing = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while cpu.is_none() || now_playing.is_none() {
        let msg = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("no value rendered")
            .unwrap();
        if msg["type"] == "slot.render" && msg["data"]["value"].is_object() {
            match msg["data"]["slotId"].as_str().unwrap() {
                "cpu" => cpu = Some(msg["data"]["value"].clone()),
                _ => now_playing = Some(msg["data"]["value"].clone()),
            }
        }
    }
    let (cpu, now_playing) = (cpu.unwrap(), now_playing.unwrap());
    assert_eq!(cpu["kind"], "cpu");
    assert_eq!(cpu["percent"], 50.0);
    assert_eq!(now_playing["kind"], "nowPlaying");
    assert_eq!(now_playing["title"], "Song");
    assert_eq!(now_playing["art"], "data:image/png;base64,AA==");
    // An unchanged now-playing reading is not re-sent: only cpu renders (if its value moved) follow.
    tokio::time::sleep(Duration::from_millis(250)).await;
    while let Ok(msg) = rx.try_recv() {
        assert_ne!(
            msg["data"]["slotId"], "np",
            "unchanged track re-rendered: {msg}"
        );
    }
    // Hiding both stops all sampling.
    show(&mut *shared.lock().await, &tx, json!([])).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (cpu_reads, player_reads) = (
        source.cpu_reads.load(SeqCst),
        source.player_reads.load(SeqCst),
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(source.cpu_reads.load(SeqCst), cpu_reads);
    assert_eq!(source.player_reads.load(SeqCst), player_reads);
    task.abort();
}

#[test]
fn declared_settings_reach_the_phone_and_keys_take_declared_live_feedback() {
    let (dir, mut host) = fixture();
    let declared = json!({"Settings":[{"key":"room","type":"enum","label":"Room","options":[{"value":"a","label":"A"}]}],"Icon":"lightbulb","Live":"level"});
    let plugin = rewrite_plugin(
        &dir,
        json!([{"UUID":"com.test.action","States":[{}],"DuoDeck":declared}]),
    );
    host.add_plugin(plugin);
    let info = host.engine_info();
    let action = &info["plugins"][0]["actions"][0];
    assert_eq!(action["duodeck"]["live"], "level");
    assert_eq!(action["duodeck"]["icon"], "lightbulb");
    assert_eq!(action["duodeck"]["settings"][0]["options"][0]["label"], "A");
    assert_eq!(
        host.plugin_list()[0]["actions"][0]["duodeck"],
        action["duodeck"]
    );
    let (phone, mut rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("k", 0, 1)])).unwrap();
    while rx.try_recv().is_ok() {}
    let feedback = |value: Value| json!({"event":"setFeedback","context":"k","payload":value});
    host.plugin_command("com.test", feedback(json!({"value": 40})))
        .unwrap();
    let render = rx.try_recv().unwrap();
    assert_eq!(render["type"], "slot.render");
    assert_eq!(
        render["data"]["value"],
        json!({"kind":"declared","live":"level","value":40.0})
    );
    // The same reading again sends nothing; a malformed one is refused.
    host.plugin_command("com.test", feedback(json!({"value": 40})))
        .unwrap();
    assert!(rx.try_recv().is_err());
    assert!(
        host.plugin_command("com.test", feedback(json!({"value": "high"})))
            .is_err()
    );
    // The reading survives a slots.show that keeps the key.
    show(&mut host, &phone, json!([visible("k", 0, 1)])).unwrap();
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| e["type"] == "slot.render" && e["data"]["value"]["value"] == 40.0)
    );
    // The optional face fields ride along.
    while rx.try_recv().is_ok() {}
    let richer = json!({"value": 40, "ring": 40, "number": "40", "unit": "%", "cap": "accent"});
    host.plugin_command("com.test", feedback(richer)).unwrap();
    let render = rx.try_recv().unwrap();
    assert_eq!(render["data"]["value"]["ring"], 40.0);
    assert_eq!(render["data"]["value"]["cap"], "accent");
}

#[test]
fn key_feedback_needs_a_declared_live_face_and_bad_declarations_reject_the_bundle() {
    let (dir, mut host) = fixture();
    let (phone, _rx) = mpsc::unbounded_channel();
    show(&mut host, &phone, json!([visible("k", 0, 1)])).unwrap();
    assert!(
        host.plugin_command(
            "com.test",
            json!({"event":"setFeedback","context":"k","payload":{"value":1}})
        )
        .is_err()
    );
    assert!(
        host.engine_info()["plugins"][0]["actions"][0]
            .get("duodeck")
            .is_none()
    );
    let root = dir.path().join("com.test.sdPlugin");
    for declared in [
        json!({"Settings":[{"key":"c","type":"colour","label":"C"}]}),
        json!({"Live":"video"}),
        json!({"Settings":[{"key":"m","type":"enum","label":"M"}]}),
    ] {
        fs::write(root.join("manifest.json"), json!({"UUID":"com.test","Version":"2.0.0","Nodejs":{"Version":"24"},"CodePath":"plugin.js","Actions":[{"UUID":"com.test.action","DuoDeck":declared}]}).to_string()).unwrap();
        assert!(Plugin::discover_one(&root).is_err(), "{declared}");
    }
}

/// Every first-party plugin in the repository (`plugins/<name>/<uuid>.sdPlugin`) loads as the engine loads an
/// installed bundle: manifest, DuoDeck block and an executable CodePath.
#[test]
fn first_party_plugins_in_the_repo_are_valid() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    let mut found = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let folder = entry.unwrap().path();
        if !folder.is_dir() {
            continue;
        }
        for bundle in fs::read_dir(&folder).unwrap() {
            let bundle = bundle.unwrap().path();
            if bundle.extension().is_none_or(|x| x != "sdPlugin") {
                continue;
            }
            let plugin = Plugin::discover_one(&bundle)
                .unwrap_or_else(|e| panic!("{}: {e:#}", bundle.display()));
            assert_eq!(
                bundle.file_stem().unwrap().to_str().unwrap(),
                plugin.manifest.uuid
            );
            for action in &plugin.manifest.actions {
                assert!(!action.tooltip.is_empty(), "{} has no Tooltip", action.uuid);
            }
            found += 1;
        }
    }
    assert!(found >= 1, "plugins/template is missing");
}

#[test]
fn engine_info_reports_auto_update_and_the_signed_update_push() {
    use base64::Engine as _;
    let (dir, mut host) = fixture();
    // No signed catalogue and no app report: everything unknown, nothing pushed.
    let info = host.engine_info();
    assert!(info["autoUpdate"].is_null());
    assert_eq!(
        info["slotLevel"],
        json!({"actions":["com.duodeck.computer.volume","com.duodeck.computer.brightness"]})
    );
    assert_eq!(info["catalogueRefresh"], true);
    assert_eq!(info["obsConnection"], true);
    assert_eq!(info["update"]["available"], false);
    assert_eq!(info["update"]["desktopBelowMinimum"], false);
    assert!(info["update"]["appMinimumBuild"].is_null());

    let mut catalogue: Value =
        serde_json::from_str(crate::install::catalogue::DEFAULT_CATALOGUE_JSON).unwrap();
    catalogue["updatedAt"] = json!("2100-01-01T00:00:00Z");
    catalogue["engine"] = json!({"latest":"0.1.5","minimum":"0.1.4","urgent":false});
    catalogue["app"] = json!({"minimumBuild":1010});
    let bytes = serde_json::to_vec(&catalogue).unwrap();
    let (key, sig) = crate::install::signature::test_sign(&[3; 32], &bytes);
    let signed = crate::install::remote::SignedCatalogue::new(
        key,
        "https://example.invalid/c.json".into(),
        dir.path().join("Catalogue"),
    );
    let sig = base64::engine::general_purpose::STANDARD.encode(sig);
    assert!(signed.accept(&bytes, sig.as_bytes()).unwrap());
    host.releases = Some(std::sync::Arc::new(signed));

    host.desktop.version = Some("0.1.3".into());
    host.desktop.auto_update = Some(false);
    let info = host.engine_info();
    assert_eq!(info["autoUpdate"], false);
    let update = &info["update"];
    assert_eq!(update["latest"], "0.1.5");
    assert_eq!(update["available"], true);
    assert_eq!(update["desktopBelowMinimum"], true);
    assert_eq!(update["appMinimumBuild"], 1010);

    host.desktop.version = Some("0.1.5".into());
    let info = host.engine_info();
    let update = &info["update"];
    assert_eq!(update["available"], false);
    assert_eq!(update["desktopBelowMinimum"], false);
}

#[test]
fn update_check_is_handed_to_a_running_app_once_and_reports_versions() {
    let (_dir, mut host) = fixture();
    assert_eq!(host.engine_info()["engineVersion"], host::ENGINE_VERSION);
    // No menu-bar app polling (an engine run from a terminal): nothing to hand the check to.
    let reply = host.request_update_check();
    assert_eq!(reply["current"], host::ENGINE_VERSION);
    assert_eq!(reply["checking"], false);
    assert_eq!(reply["updating"], false);
    assert!(!host.desktop_poll(Some("0.1.3"), Some(true)));
    // The app is running: the check is queued, handed over on the next poll, and only once.
    let reply = host.request_update_check();
    assert_eq!(reply["current"], "0.1.3");
    assert!(reply["latest"].is_null());
    assert_eq!(reply["checking"], true);
    assert_eq!(reply["updating"], true);
    assert!(host.desktop_poll(None, None));
    assert!(!host.desktop_poll(None, None));
    // Automatic updates off: the app still checks (and asks on the Mac), but does not install by itself.
    host.desktop_poll(None, Some(false));
    let reply = host.request_update_check();
    assert_eq!(reply["checking"], true);
    assert_eq!(reply["updating"], false);
    assert!(host.desktop_poll(None, None));
}

#[tokio::test]
async fn screen_stream_protocol_advertises_capability_and_handles_lifecycle() {
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    async fn send_recv(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        msg: Value,
    ) -> Value {
        ws.send(ClientMessage::Text(msg.to_string().into()))
            .await
            .unwrap();
        let want_id = msg.get("id").cloned();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let v: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
            if want_id.is_none() || v.get("id") == want_id.as_ref() {
                return v;
            }
        }
    }

    // 1. Unauthenticated screen.start is rejected.
    let mut unauth = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    let resp = send_recv(
        &mut unauth,
        json!({"id": 1, "type": "screen.start", "params": {"version": 1}}),
    )
    .await;
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"]["code"], "unauthorized");

    // 2. Authenticated session sees screen capability + screenRecording permission in engine.info.
    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    let hello = send_recv(
        &mut ws,
        json!({"id": 1, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-1", "deviceName": "Test Duo", "token": "ignored-in-fixture"}}),
    )
    .await;
    assert_eq!(hello["ok"], true);

    let info = send_recv(
        &mut ws,
        json!({"id": 2, "type": "engine.info", "params": {}}),
    )
    .await;
    assert_eq!(info["ok"], true);
    assert!(info["result"]["permissions"]["screenRecording"].is_boolean());
    if cfg!(target_os = "macos") {
        assert_eq!(info["result"]["screen"]["version"], 1);
        assert_eq!(info["result"]["screen"]["codecs"], json!(["h264"]));
    } else {
        assert!(info["result"]["screen"].is_null());
    }

    // 3. Version and codec validation work over the wire.
    let bad_ver = send_recv(
        &mut ws,
        json!({"id": 3, "type": "screen.start", "params": {"version": 99}}),
    )
    .await;
    assert_eq!(bad_ver["ok"], false);
    assert_eq!(bad_ver["error"]["code"], "unsupported_version");

    let bad_codec = send_recv(
        &mut ws,
        json!({"id": 4, "type": "screen.start", "params": {"version": 1, "codec": "av1"}}),
    )
    .await;
    assert_eq!(bad_codec["ok"], false);
    assert_eq!(bad_codec["error"]["code"], "unsupported_codec");

    // 4. screen.stop and screen.keyframe are idempotent and succeed cleanly.
    let stop = send_recv(
        &mut ws,
        json!({"id": 5, "type": "screen.stop", "params": {}}),
    )
    .await;
    assert_eq!(stop["ok"], true);
    assert_eq!(stop["result"]["stopped"], true);

    let kf = send_recv(
        &mut ws,
        json!({"id": 6, "type": "screen.keyframe", "params": {}}),
    )
    .await;
    assert_eq!(kf["ok"], true);
    assert_eq!(kf["result"]["requested"], true);

    server.abort();
}

#[tokio::test]
async fn revoking_a_phone_closes_its_socket_and_drops_its_screen_stream() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

    let _screen_lock = screen::SCREEN_TEST_LOCK.lock().await;
    let (_dir, mut host) = fixture();
    host.security.insecure_fixture = false;
    let code = host.security.pair();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    async fn send_recv(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        msg: Value,
    ) -> Value {
        ws.send(ClientMessage::Text(msg.to_string().into()))
            .await
            .unwrap();
        let want_id = msg.get("id").cloned();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let v: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
            if want_id.is_none() || v.get("id") == want_id.as_ref() {
                return v;
            }
        }
    }

    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    let claimed = send_recv(
        &mut ws,
        json!({"id": 1, "type": "pair.claim", "params": {"code": code, "deviceId": "dev-revoke", "deviceName": "Test Duo"}}),
    )
    .await;
    assert_eq!(claimed["ok"], true);
    let token = claimed["result"]["token"].as_str().unwrap().to_owned();

    let hello = send_recv(
        &mut ws,
        json!({"id": 2, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-revoke", "deviceName": "Test Duo", "token": token}}),
    )
    .await;
    assert_eq!(hello["ok"], true);

    let dropped = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-revoke",
        Some(screen::MockStartBehavior::simple(dropped.clone())),
    );
    let started = send_recv(
        &mut ws,
        json!({"id": 3, "type": "screen.start", "params": {"version": 1}}),
    )
    .await;
    screen::set_mock_start_hook("dev-revoke", None);
    assert_eq!(started["ok"], true);
    assert_eq!(started["result"]["streamGen"], 1);
    assert!(!dropped.load(Ordering::SeqCst));

    // Revoking the device closes the phone socket and drops the active ScreenSession.
    desktop::revoke(&mut *shared.lock().await, "dev-revoke").unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !dropped.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "ScreenSession was not dropped after device revocation"
    );
    // Socket should now report Close / EOF.
    let next = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
        .await
        .unwrap();
    assert!(
        matches!(
            next,
            None | Some(Ok(ClientMessage::Close(_))) | Some(Err(_))
        ),
        "expected closed socket after revoke, got {next:?}"
    );
    server.abort();
}

#[tokio::test]
async fn screen_start_stop_serialization_cancelled_terminal_and_fresh_channel() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

    let _screen_lock = screen::SCREEN_TEST_LOCK.lock().await;
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    async fn recv_json(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        want_id: u64,
    ) -> (Value, Vec<Vec<u8>>) {
        let mut bins = Vec::new();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match frame {
                ClientMessage::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v.get("id").and_then(Value::as_u64) == Some(want_id) {
                        return (v, bins);
                    }
                }
                ClientMessage::Binary(b) => bins.push(b.to_vec()),
                _ => {}
            }
        }
    }

    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    ws.send(ClientMessage::Text(
        json!({"id": 1, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-n1", "deviceName": "Test Duo", "token": "ignored"}}).to_string().into(),
    ))
    .await
    .unwrap();
    let (hello, _) = recv_json(&mut ws, 1).await;
    assert_eq!(hello["ok"], true);

    // N1 + N7: rapid start -> stop (with slow drop) -> start succeeds without "busy" and delivers the new stream's initial IDR.
    let d1 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-n1",
        Some(screen::MockStartBehavior {
            dropped: d1.clone(),
            start_delay: None,
            drop_delay: Some(std::time::Duration::from_millis(120)),
            terminal_state: -1,
            initial_idr: true,
            initial_cursor: None,
        }),
    );
    ws.send(ClientMessage::Text(
        json!({"id": 10, "type": "screen.start", "params": {"version": 1}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (r1, mut bins1) = recv_json(&mut ws, 10).await;
    assert_eq!(r1["ok"], true);
    let gen1 = r1["result"]["streamGen"].as_u64().unwrap() as u16;
    if bins1.is_empty() {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let ClientMessage::Binary(b) = frame {
            bins1.push(b.to_vec());
        }
    }
    assert!(
        !bins1.is_empty(),
        "N7: initial IDR from fresh channel should arrive"
    );
    let vf1 = screen::VideoFrame::decode(&bins1[0]).unwrap();
    assert_eq!(vf1.stream_gen, gen1);
    assert_eq!(vf1.flags & screen::FLAG_KEYFRAME, screen::FLAG_KEYFRAME);

    // Immediately fire stop + start back-to-back while drop_delay (120 ms) is running.
    let d2 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-n1",
        Some(screen::MockStartBehavior {
            dropped: d2.clone(),
            start_delay: None,
            drop_delay: None,
            terminal_state: -1,
            initial_idr: true,
            initial_cursor: None,
        }),
    );
    ws.send(ClientMessage::Text(
        json!({"id": 11, "type": "screen.stop", "params": {}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws.send(ClientMessage::Text(
        json!({"id": 12, "type": "screen.start", "params": {"version": 1}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (stop_r, _) = recv_json(&mut ws, 11).await;
    assert_eq!(stop_r["ok"], true);
    assert!(
        d1.load(Ordering::SeqCst),
        "N1: previous stream dropped before next start"
    );
    let (r2, mut bins2) = recv_json(&mut ws, 12).await;
    assert_eq!(
        r2["ok"], true,
        "N1: rapid restart must not fail with busy: {r2}"
    );
    let gen2 = r2["result"]["streamGen"].as_u64().unwrap() as u16;
    assert!(gen2 > gen1);
    if bins2.is_empty() {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let ClientMessage::Binary(b) = frame {
            bins2.push(b.to_vec());
        }
    }
    assert!(
        !bins2.is_empty(),
        "N7: second stream's initial IDR should arrive"
    );
    assert_eq!(
        screen::VideoFrame::decode(&bins2[0]).unwrap().stream_gen,
        gen2
    );

    // N3a: superseded screen.start gets "cancelled" reply.
    let d3 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-n1",
        Some(screen::MockStartBehavior {
            dropped: d3.clone(),
            start_delay: Some(std::time::Duration::from_millis(120)),
            drop_delay: None,
            terminal_state: -1,
            initial_idr: false,
            initial_cursor: None,
        }),
    );
    ws.send(ClientMessage::Text(
        json!({"id": 13, "type": "screen.start", "params": {"version": 1}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws.send(ClientMessage::Text(
        json!({"id": 14, "type": "screen.stop", "params": {}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (r3, _) = recv_json(&mut ws, 13).await;
    assert_eq!(r3["ok"], false);
    assert_eq!(r3["error"]["code"], "cancelled");
    let (r4, _) = recv_json(&mut ws, 14).await;
    assert_eq!(r4["ok"], true);

    // N3b: stream that enters locked terminal state before start completes returns screen_locked and drops cleanly.
    let d4 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-n1",
        Some(screen::MockStartBehavior {
            dropped: d4.clone(),
            start_delay: None,
            drop_delay: None,
            terminal_state: 1, // locked
            initial_idr: false,
            initial_cursor: None,
        }),
    );
    ws.send(ClientMessage::Text(
        json!({"id": 15, "type": "screen.start", "params": {"version": 1}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (r5, _) = recv_json(&mut ws, 15).await;
    screen::set_mock_start_hook("dev-n1", None);
    assert_eq!(r5["ok"], false);
    assert_eq!(r5["error"]["code"], "screen_locked");
    assert!(
        d4.load(Ordering::SeqCst),
        "N3: terminal stream dropped before returning error"
    );

    // N2: dedicated writer task never blocks input or revocation even while a stream is active.
    let d5 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-n1",
        Some(screen::MockStartBehavior {
            dropped: d5.clone(),
            start_delay: None,
            drop_delay: None,
            terminal_state: -1,
            initial_idr: true,
            initial_cursor: None,
        }),
    );
    ws.send(ClientMessage::Text(
        json!({"id": 16, "type": "screen.start", "params": {"version": 1}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (r6, _) = recv_json(&mut ws, 16).await;
    screen::set_mock_start_hook("dev-n1", None);
    assert_eq!(r6["ok"], true);
    // Ping + engine.info are answered promptly via prioritized control channel.
    ws.send(ClientMessage::Ping(vec![1, 2, 3].into()))
        .await
        .unwrap();
    ws.send(ClientMessage::Text(
        json!({"id": 17, "type": "engine.info", "params": {}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let (info, _) = recv_json(&mut ws, 17).await;
    assert_eq!(info["ok"], true);

    drop(ws);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !d5.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        d5.load(Ordering::SeqCst),
        "disconnect dropped active stream via screen_worker"
    );
    server.abort();
}

#[tokio::test]
async fn cross_socket_reconnect_waits_for_prior_teardown_without_busy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

    let _screen_lock = screen::SCREEN_TEST_LOCK.lock().await;
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    async fn send_recv(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        msg: Value,
    ) -> Value {
        ws.send(ClientMessage::Text(msg.to_string().into()))
            .await
            .unwrap();
        let want_id = msg.get("id").cloned();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let ClientMessage::Text(t) = frame {
                let v: Value = serde_json::from_str(&t).unwrap();
                if want_id.is_none() || v.get("id") == want_id.as_ref() {
                    return v;
                }
            }
        }
    }

    // Socket 1 starts a stream whose teardown takes 150 ms.
    let d1 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-reconn",
        Some(screen::MockStartBehavior {
            dropped: d1.clone(),
            start_delay: None,
            drop_delay: Some(std::time::Duration::from_millis(150)),
            terminal_state: -1,
            initial_idr: false,
            initial_cursor: None,
        }),
    );
    let mut ws1 = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    assert_eq!(
        send_recv(&mut ws1, json!({"id": 1, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-reconn", "deviceName": "Test Duo", "token": "ignored"}})).await["ok"],
        true
    );
    assert_eq!(
        send_recv(
            &mut ws1,
            json!({"id": 2, "type": "screen.start", "params": {"version": 1}})
        )
        .await["ok"],
        true
    );

    // Drop socket 1 and immediately reconnect socket 2 for the same deviceId.
    let d2 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-reconn",
        Some(screen::MockStartBehavior::simple(d2.clone())),
    );
    drop(ws1);

    let mut ws2 = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    assert_eq!(
        send_recv(&mut ws2, json!({"id": 1, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-reconn", "deviceName": "Test Duo", "token": "ignored"}})).await["ok"],
        true
    );
    let r2 = send_recv(
        &mut ws2,
        json!({"id": 2, "type": "screen.start", "params": {"version": 1}}),
    )
    .await;
    screen::set_mock_start_hook("dev-reconn", None);
    assert_eq!(
        r2["ok"], true,
        "R3-2: quick reconnect must not fail with busy: {r2}"
    );
    assert!(
        d1.load(Ordering::SeqCst),
        "R3-2: prior socket's stream dropped before new socket started"
    );

    drop(ws2);
    // Wait for socket 2's stream teardown before releasing SCREEN_TEST_LOCK.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !d2.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(d2.load(Ordering::SeqCst));
    server.abort();
}

#[tokio::test]
async fn screen_start_cursor_opt_in_and_fallback() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

    let _screen_lock = screen::SCREEN_TEST_LOCK.lock().await;
    let (_dir, host) = fixture();
    let shared = Arc::new(Mutex::new(host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v0", get(phone_upgrade))
        .with_state(shared.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    async fn send_recv_with_events(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        msg: Value,
    ) -> (Value, Vec<Value>) {
        ws.send(ClientMessage::Text(msg.to_string().into()))
            .await
            .unwrap();
        let want_id = msg.get("id").cloned();
        let mut events = Vec::new();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let ClientMessage::Text(t) = frame {
                let v: Value = serde_json::from_str(&t).unwrap();
                if want_id.is_some() && v.get("id") == want_id.as_ref() {
                    return (v, events);
                }
                events.push(v);
            }
        }
    }

    let mut ws = connect_async(format!("ws://{address}/v0")).await.unwrap().0;
    let (hello, _) = send_recv_with_events(
        &mut ws,
        json!({"id": 1, "type": "hello", "params": {"app": "test", "version": "0.1.0", "deviceId": "dev-cursor", "deviceName": "Test Duo", "token": "ignored"}}),
    )
    .await;
    assert_eq!(hello["ok"], true);

    // 1. Without "cursor" field: engine behaves as before (no "cursor" in reply, no screen.cursor event).
    let d1 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-cursor",
        Some(screen::MockStartBehavior {
            initial_cursor: Some((0.25, 0.75, true)),
            ..screen::MockStartBehavior::simple(d1.clone())
        }),
    );
    let (r1, ev1) = send_recv_with_events(
        &mut ws,
        json!({"id": 2, "type": "screen.start", "params": {"version": 1}}),
    )
    .await;
    assert_eq!(r1["ok"], true);
    assert!(r1["result"].get("cursor").is_none());
    assert!(
        ev1.iter().all(|e| e["type"] != "screen.cursor"),
        "embedded cursor mode must not emit screen.cursor"
    );

    // 2. With "cursor": "client": engine announces "cursor": "client" and emits screen.cursor with matching streamGen.
    let d2 = Arc::new(AtomicBool::new(false));
    screen::set_mock_start_hook(
        "dev-cursor",
        Some(screen::MockStartBehavior {
            initial_cursor: Some((0.42, 0.31, true)),
            ..screen::MockStartBehavior::simple(d2.clone())
        }),
    );
    let (r2, mut ev2) = send_recv_with_events(
        &mut ws,
        json!({"id": 3, "type": "screen.start", "params": {"version": 1, "cursor": "client"}}),
    )
    .await;
    screen::set_mock_start_hook("dev-cursor", None);
    assert_eq!(r2["ok"], true);
    assert_eq!(r2["result"]["cursor"], "client");
    let gen2 = r2["result"]["streamGen"].as_u64().unwrap();
    if !ev2.iter().any(|e| e["type"] == "screen.cursor")
        && let Ok(Some(Ok(ClientMessage::Text(t)))) =
            tokio::time::timeout(std::time::Duration::from_secs(1), ws.next()).await
    {
        ev2.push(serde_json::from_str(&t).unwrap());
    }
    let cursor = ev2
        .iter()
        .find(|e| e["type"] == "screen.cursor")
        .expect("expected screen.cursor event in client cursor mode");
    assert_eq!(cursor["data"]["streamGen"], gen2);
    assert_eq!(cursor["data"]["x"], 0.42);
    assert_eq!(cursor["data"]["y"], 0.31);
    assert_eq!(cursor["data"]["visible"], true);

    let (stop, _) = send_recv_with_events(
        &mut ws,
        json!({"id": 4, "type": "screen.stop", "params": {}}),
    )
    .await;
    assert_eq!(stop["ok"], true);
    assert!(d2.load(Ordering::SeqCst));
    server.abort();
}
