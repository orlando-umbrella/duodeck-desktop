use super::*;
use crate::{
    host::Host,
    model::{Profile, Store},
    phone_upgrade_with_installer, plugin_upgrade,
};
use axum::{Router, routing::get};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
};
use tokio::{net::TcpListener, sync::Mutex};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use zip::{ZipWriter, write::SimpleFileOptions};

fn build_plugin_zip(plugin_id: &str, version: &str) -> (Vec<u8>, String) {
    build_plugin_zip_with(plugin_id, version, 0, true)
}

/// `pad` adds a stored (uncompressed) file so the archive is big enough to report download progress;
/// `node` false makes a native manifest whose "binary" is a directory (cannot be launched).
fn build_plugin_zip_with(
    plugin_id: &str,
    version: &str,
    pad: usize,
    node: bool,
) -> (Vec<u8>, String) {
    let mut manifest = json!({
        "UUID": plugin_id,
        "Name": "Fixture Plugin",
        "Version": version,
        "Nodejs": { "Version": "24" },
        "CodePath": "plugin.js",
        "Actions": [{
            "UUID": format!("{plugin_id}.ping"),
            "Name": "Ping",
            "States": [{ "Title": version }]
        }]
    });
    if !node {
        manifest.as_object_mut().unwrap().remove("Nodejs");
    }
    // Tiny real Node.js Stream Deck plugin that registers over WebSocket and stays alive.
    let script = r#"
const args = process.argv.slice(2);
const getArg = (k) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : null; };
const port = getArg("-port");
const uuid = getArg("-pluginUUID");
const reg = getArg("-registerEvent");
const ws = new WebSocket(`ws://127.0.0.1:${port}`);
ws.addEventListener("open", () => {
  ws.send(JSON.stringify({ event: reg, uuid }));
});
ws.addEventListener("close", () => process.exit(0));
"#;

    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        let prefix = format!("{plugin_id}.sdPlugin");
        zip.start_file(format!("{prefix}/manifest.json"), opts)
            .unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        if node {
            zip.start_file(format!("{prefix}/plugin.js"), opts).unwrap();
            zip.write_all(script.as_bytes()).unwrap();
        } else {
            // A directory as the "binary": loads fine, cannot be launched.
            zip.add_directory(format!("{prefix}/plugin.js/"), opts)
                .unwrap();
        }
        if pad > 0 {
            zip.start_file(
                format!("{prefix}/pad.bin"),
                opts.compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
            zip.write_all(&vec![7u8; pad]).unwrap();
        }
        zip.finish().unwrap();
    }
    let bytes = buf.into_inner();
    let sha = hex::encode(Sha256::digest(&bytes));
    (bytes, sha)
}

fn build_zip_slip_archive() -> (Vec<u8>, String) {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        zip.start_file("../escape.txt", opts).unwrap();
        zip.write_all(b"escaped").unwrap();
        zip.finish().unwrap();
    }
    let bytes = buf.into_inner();
    let sha = hex::encode(Sha256::digest(&bytes));
    (bytes, sha)
}

fn catalogue_json(entries: Value) -> String {
    json!({
        "schemaVersion": 1,
        "updatedAt": "2026-12-13T00:00:00Z",
        "plugins": entries
    })
    .to_string()
}

fn fixture_entry(
    id: &str,
    version: &str,
    url: &str,
    sha256: &str,
    size: usize,
    os: Value,
    runtime: &str,
) -> Value {
    json!({
        "id": id,
        "name": "Fixture Plugin",
        "author": "DuoDeck",
        "description": "Local fixture plugin for round-trip tests.",
        "category": "productivity",
        "license": "MIT",
        "repository": "https://example.com/fixture",
        "version": version,
        "runtime": runtime,
        "os": os,
        "download": {
            "url": url,
            "sha256": sha256,
            "sizeBytes": size
        },
        "actionsCount": 1,
        "tested": {
            "status": "verified",
            "os": [std::env::consts::OS],
            "testedAt": "2026-12-13",
            "engineVersion": "0.1.0",
            "notes": "Test fixture"
        }
    })
}

async fn send_req(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    id: u64,
    msg_type: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    ws.send(Message::Text(
        json!({ "id": id, "type": msg_type, "params": params })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let mut events = Vec::new();
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(10), ws.next())
            .await
            .expect("timed out waiting for response")
            .expect("stream closed")
            .expect("ws error");
        if let Message::Text(text) = frame {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v.get("id") == Some(&json!(id)) {
                return (v, events);
            }
            events.push(v);
        }
    }
}

#[test]
fn embedded_catalogue_links_icons_but_does_not_embed_them() {
    let cat = Catalogue::parse(catalogue::DEFAULT_CATALOGUE_JSON).unwrap();
    for p in &cat.plugins {
        assert!(p.icon.is_none(), "{} embeds an icon image", p.id);
        if let Some(url) = &p.icon_url {
            assert!(
                url.starts_with("https://raw.githubusercontent.com/"),
                "{} icon_url is not a pinned raw GitHub URL: {url}",
                p.id
            );
        }
    }
    assert!(
        cat.plugins.iter().filter(|p| p.icon_url.is_some()).count() * 2 > cat.plugins.len(),
        "most plugins should have an icon_url (run catalogue/tools/resolve-icon-urls.mjs)"
    );
    // plugin.catalogue sends the field on under its camelCase name.
    let sent = serde_json::to_value(&cat).unwrap();
    assert!(
        sent["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["iconUrl"].is_string())
    );
}

#[test]
fn catalogue_rejects_a_non_https_icon_url() {
    let entry = json!({
        "id": "x.y", "name": "X", "author": "a", "description": "d", "category": "music",
        "license": "MIT", "repository": "https://example.com", "version": "1", "runtime": "nodejs",
        "os": ["macos"], "actionsCount": 1, "iconUrl": "http://example.com/i.png",
        "download": { "url": "https://example.com/x.zip", "sha256": "0".repeat(64), "sizeBytes": 1 },
        "tested": { "status": "untested", "os": [], "testedAt": null, "engineVersion": null, "notes": "" }
    });
    let err = Catalogue::parse(&catalogue_json(json!([entry]))).unwrap_err();
    assert!(format!("{err:#}").contains("icon_url must be https"));
}

#[tokio::test]
async fn catalogue_icons_are_fetched_once_cached_and_validated() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let png: Vec<u8> = [PNG_MAGIC, b"fake-image-data"].concat();
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/ok.png",
            get({
                let (png, hits) = (png.clone(), hits.clone());
                move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let png = png.clone();
                    async move { png }
                }
            }),
        )
        .route("/not-a-png", get(|| async { "<html>nope</html>" }))
        .route(
            "/huge.png",
            get(|| async { [PNG_MAGIC, &vec![0u8; 300 * 1024]].concat() }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let cache = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();

    let first = cached_icon(&client, cache.path(), &format!("{base}/ok.png")).await;
    assert!(
        first
            .as_deref()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    let second = cached_icon(&client, cache.path(), &format!("{base}/ok.png")).await;
    assert_eq!(first, second);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "second call must come from the cache"
    );

    assert!(
        cached_icon(&client, cache.path(), &format!("{base}/not-a-png"))
            .await
            .is_none()
    );
    assert!(
        cached_icon(&client, cache.path(), &format!("{base}/huge.png"))
            .await
            .is_none()
    );
    assert!(
        cached_icon(&client, cache.path(), &format!("{base}/missing"))
            .await
            .is_none()
    );
    assert!(
        cached_icon(&client, cache.path(), "http://127.0.0.1:9/unreachable.png")
            .await
            .is_none()
    );
}

/// A phone skips a `buttons` entry that breaks a rule, so a slip would go unnoticed: catch it here
/// (docs/PROTOCOL.md, "Button looks").
#[test]
fn embedded_button_looks_follow_the_rules() {
    let cat = Catalogue::parse(catalogue::DEFAULT_CATALOGUE_JSON).unwrap();
    let Some(buttons) = cat.buttons else { return };
    let text = |v: &Value, max: usize| {
        v.as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= max)
    };
    let id = |s: &str| {
        (1..=200).contains(&s.len())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let glyph = |v: &Value| {
        text(v, 40)
            && v.as_str()
                .unwrap()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    for (action, entry) in buttons.as_object().expect("buttons is an object") {
        assert!(id(action), "{action}");
        for (field, value) in entry.as_object().expect("an entry is an object") {
            let ok = match field.as_str() {
                "name" => text(value, 40),
                "search" => text(value, 200),
                "summary" => text(value, 80),
                "off" => text(value, 120),
                "size" => ["small", "medium", "large"].iter().any(|s| value == s),
                "symbol" => match value {
                    Value::Object(states) => !states.is_empty() && states.values().all(glyph),
                    one => glyph(one),
                },
                "new" => {
                    text(&value["text"], 60)
                        && value["date"].as_str().is_some_and(|d| {
                            d.len() == 10 && d.chars().all(|c| c.is_ascii_digit() || c == '-')
                        })
                }
                "supersedes" => value.as_array().is_some_and(|list| {
                    list.len() <= 20 && list.iter().all(|v| v.as_str().is_some_and(id))
                }),
                _ => false,
            };
            assert!(ok, "{action}: {field}");
        }
    }
}

#[test]
fn embedded_catalogue_is_valid() {
    let cat = Catalogue::parse(catalogue::DEFAULT_CATALOGUE_JSON).unwrap();
    assert_eq!(cat.schema_version, 1);
    assert!(cat.plugins.len() >= 15);
    let mut ids = HashSet::new();
    let valid_cats = ["streaming", "smart-home", "music", "productivity"];
    let valid_os = ["macos", "windows", "linux"];
    let valid_rt = ["nodejs", "native", "html"];
    for p in &cat.plugins {
        assert!(ids.insert(p.id.clone()), "duplicate id {}", p.id);
        assert!(
            valid_cats.contains(&p.category.as_str()),
            "bad category {}",
            p.category
        );
        assert!(
            valid_rt.contains(&p.runtime.as_str()),
            "bad runtime {}",
            p.runtime
        );
        assert!(!p.os.is_empty());
        for o in &p.os {
            assert!(valid_os.contains(&o.as_str()), "bad os {o}");
        }
        assert!(!p.license.is_empty() && p.license != "NONE");
    }
    let verified_count = cat
        .plugins
        .iter()
        .filter(|p| p.tested.status == "verified")
        .count();
    assert!(
        verified_count >= 10,
        "expected at least 10 verified plugins, got {verified_count}"
    );
}

#[tokio::test]
async fn install_update_remove_round_trip_from_local_fixture() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("Plugins");
    let store_path = tmp.path().join("settings.json");
    let cat_path = tmp.path().join("catalogue.json");

    let plugin_id = "com.duodeck.fixture";
    let (zip_v1, sha_v1) = build_plugin_zip(plugin_id, "1.0.0");
    let (zip_v2, sha_v2) = build_plugin_zip(plugin_id, "2.0.0");
    let (zip_slip, sha_slip) = build_zip_slip_archive();

    let v1_bytes = zip_v1.clone();
    let v2_bytes = zip_v2.clone();
    let slip_bytes = zip_slip.clone();
    let fixture_router = Router::new()
        .route("/v1.zip", get(move || async move { v1_bytes.clone() }))
        .route("/v2.zip", get(move || async move { v2_bytes.clone() }))
        .route("/slip.zip", get(move || async move { slip_bytes.clone() }));
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let http_task = tokio::spawn(async move { axum::serve(http_listener, fixture_router).await });

    let other_os = if std::env::consts::OS == "macos" {
        "windows"
    } else {
        "macos"
    };
    let write_cat = |version: &str, url: &str, sha: &str, size: usize| {
        let content = catalogue_json(json!([
            fixture_entry(
                plugin_id,
                version,
                url,
                sha,
                size,
                json!([std::env::consts::OS]),
                "nodejs"
            ),
            fixture_entry(
                "com.duodeck.badsha",
                "1.0.0",
                &format!("http://{http_addr}/v1.zip"),
                &"0".repeat(64),
                zip_v1.len(),
                json!([std::env::consts::OS]),
                "nodejs"
            ),
            fixture_entry(
                "com.duodeck.slip",
                "1.0.0",
                &format!("http://{http_addr}/slip.zip"),
                &sha_slip,
                zip_slip.len(),
                json!([std::env::consts::OS]),
                "nodejs"
            ),
            fixture_entry(
                "com.duodeck.otheros",
                "1.0.0",
                &format!("http://{http_addr}/v1.zip"),
                &sha_v1,
                zip_v1.len(),
                json!([other_os]),
                "nodejs"
            ),
            fixture_entry(
                "com.duodeck.htmlonly",
                "1.0.0",
                &format!("http://{http_addr}/v1.zip"),
                &sha_v1,
                zip_v1.len(),
                json!([std::env::consts::OS]),
                "html"
            ),
        ]));
        fs::write(&cat_path, content).unwrap();
    };
    write_cat(
        "1.0.0",
        &format!("http://{http_addr}/v1.zip"),
        &sha_v1,
        zip_v1.len(),
    );

    let shared = Arc::new(Mutex::new(Host {
        security: {
            let mut s = crate::security::Security::load(tmp.path()).unwrap();
            s.insecure_fixture = true;
            s
        },
        plugins: Vec::new(),
        profile: Profile {
            name: "Default".into(),
            keys: Default::default(),
        },
        store: Store::load(&store_path).unwrap(),
        store_path,
        computer_name: "Test Mac".into(),
        decks: HashMap::new(),
        connections: HashMap::new(),
        inspectors: HashMap::new(),
        releases: None,
        desktop: Default::default(),
    }));

    let plugin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plugin_port = plugin_listener.local_addr().unwrap().port();
    let plugin_app = Router::new()
        .route("/", get(plugin_upgrade))
        .with_state(shared.clone());
    let plugin_task = tokio::spawn(async move { axum::serve(plugin_listener, plugin_app).await });

    let installer = Arc::new(Installer::new(
        plugin_dir.clone(),
        plugin_port,
        CatalogueSource::File(cat_path.clone()),
    ));
    let phone_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let phone_addr = phone_listener.local_addr().unwrap();
    let phone_app = Router::new()
        .route("/v0", get(phone_upgrade_with_installer))
        .with_state((shared.clone(), installer.clone(), "http".into()));
    let phone_task = tokio::spawn(async move {
        axum::serve(
            phone_listener,
            phone_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });

    let (mut ws, _) = connect_async(format!("ws://{phone_addr}/v0"))
        .await
        .unwrap();

    // Must reject before hello
    let (res, _) = send_req(&mut ws, 1, "plugin.list", json!({})).await;
    assert_eq!(res["ok"], false);
    let (mut ws, _) = connect_async(format!("ws://{phone_addr}/v0"))
        .await
        .unwrap();

    let (res, _) = send_req(
        &mut ws,
        2,
        "hello",
        json!({"app":"test","version":"0.1.0","deviceId":"phone-1","deviceName":"Test Phone"}),
    )
    .await;
    assert_eq!(res["ok"], true);

    // A refresh on request: this fixture's file source has nothing newer, and says which list it uses.
    let (res, _) = send_req(&mut ws, 30, "catalogue.refresh", json!({})).await;
    assert_eq!(
        res["result"],
        json!({"updatedAt": "2026-12-13T00:00:00Z", "changed": false})
    );

    // plugin.catalogue
    let (res, _) = send_req(&mut ws, 3, "plugin.catalogue", json!({})).await;
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["plugins"].as_array().unwrap().len(), 5);

    // plugin.list before install (only builtin)
    let (res, _) = send_req(&mut ws, 4, "plugin.list", json!({})).await;
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(res["result"]["plugins"][0]["builtin"], true);

    // Security & validation errors
    let (res, _) = send_req(
        &mut ws,
        5,
        "plugin.install",
        json!({"id": "com.duodeck.badsha"}),
    )
    .await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "checksum_mismatch");

    let (res, _) = send_req(
        &mut ws,
        6,
        "plugin.install",
        json!({"id": "com.duodeck.slip"}),
    )
    .await;
    assert_eq!(res["ok"], false);
    assert!(!tmp.path().join("escape.txt").exists());

    let (res, _) = send_req(
        &mut ws,
        7,
        "plugin.install",
        json!({"id": "com.duodeck.otheros"}),
    )
    .await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "unsupported_os");

    let (res, _) = send_req(
        &mut ws,
        8,
        "plugin.install",
        json!({"id": "com.duodeck.htmlonly"}),
    )
    .await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "unsupported_runtime");

    let (res, _) = send_req(
        &mut ws,
        9,
        "plugin.remove",
        json!({"id": computer::PLUGIN_ID}),
    )
    .await;
    assert_eq!(res["ok"], false);

    // Install v1.0.0
    let (res, events) = send_req(&mut ws, 10, "plugin.install", json!({"id": plugin_id})).await;
    assert_eq!(res["ok"], true, "install failed: {res}");
    assert_eq!(res["result"]["version"], "1.0.0");
    assert_eq!(res["result"]["installed"], true);
    assert!(
        plugin_dir
            .join(format!("{plugin_id}.sdPlugin/manifest.json"))
            .is_file()
    );

    let stages: Vec<&str> = events
        .iter()
        .filter(|e| e["type"] == "plugin.progress")
        .filter_map(|e| e["data"]["stage"].as_str())
        .collect();
    assert!(stages.contains(&"downloading"), "stages: {stages:?}");
    assert!(stages.contains(&"verifying"), "stages: {stages:?}");
    assert!(stages.contains(&"extracting"), "stages: {stages:?}");
    assert!(stages.contains(&"starting"), "stages: {stages:?}");
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "plugin.installed" && e["data"]["id"] == plugin_id)
    );

    // Wait for the real Node.js fixture plugin to connect over SDK WebSocket. Starting Node on a
    // shared CI runner while the rest of the suite runs in parallel can take seconds.
    let mut connected = false;
    for _ in 0..200 {
        if shared.lock().await.connections.contains_key(plugin_id) {
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        connected,
        "installed Node.js fixture plugin did not register"
    );

    // plugin.list now shows installed & connected
    let (res, _) = send_req(&mut ws, 11, "plugin.list", json!({})).await;
    let listed = res["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == plugin_id)
        .expect("installed plugin missing from plugin.list");
    assert_eq!(listed["version"], "1.0.0");
    assert_eq!(listed["connected"], true);

    // Duplicate install is rejected
    let (res, _) = send_req(&mut ws, 12, "plugin.install", json!({"id": plugin_id})).await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "already_installed");

    // Update when already current is a no-op
    let (res, _) = send_req(&mut ws, 13, "plugin.update", json!({"id": plugin_id})).await;
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["updated"], false);

    // Bump catalogue to v2.0.0 and update
    write_cat(
        "2.0.0",
        &format!("http://{http_addr}/v2.zip"),
        &sha_v2,
        zip_v2.len(),
    );
    let (res, events) = send_req(&mut ws, 14, "plugin.update", json!({"id": plugin_id})).await;
    assert_eq!(res["ok"], true, "update failed: {res}");
    assert_eq!(res["result"]["updated"], true);
    assert_eq!(res["result"]["previousVersion"], "1.0.0");
    assert_eq!(res["result"]["version"], "2.0.0");
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "plugin.installed" && e["data"]["updated"] == true)
    );

    let (res, _) = send_req(&mut ws, 15, "plugin.list", json!({})).await;
    let listed = res["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == plugin_id)
        .unwrap();
    assert_eq!(listed["version"], "2.0.0");

    // Remove plugin
    let (res, events) = send_req(&mut ws, 16, "plugin.remove", json!({"id": plugin_id})).await;
    assert_eq!(res["ok"], true, "remove failed: {res}");
    assert_eq!(res["result"]["removed"], true);
    assert!(!plugin_dir.join(format!("{plugin_id}.sdPlugin")).exists());
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "plugin.removed" && e["data"]["id"] == plugin_id)
    );

    let (res, _) = send_req(&mut ws, 17, "plugin.list", json!({})).await;
    assert!(
        !res["result"]["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == plugin_id)
    );

    installer.stop_all().await;
    phone_task.abort();
    plugin_task.abort();
    http_task.abort();
}

fn throttled(bytes: Vec<u8>, chunk: usize, delay_ms: u64) -> axum::response::Response {
    let len = bytes.len();
    let stream = futures_util::stream::unfold((bytes, 0usize), move |(bytes, at)| async move {
        if at >= bytes.len() {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        let end = (at + chunk).min(bytes.len());
        let piece = axum::body::Bytes::copy_from_slice(&bytes[at..end]);
        Some((Ok::<_, std::io::Error>(piece), (bytes, end)))
    });
    axum::response::Response::builder()
        .header("content-length", len)
        .body(axum::body::Body::from_stream(stream))
        .unwrap()
}

struct Env {
    _tmp: tempfile::TempDir,
    shared: Arc<Mutex<Host>>,
    installer: Arc<Installer>,
    plugin_dir: PathBuf,
    cat_path: PathBuf,
    phone_addr: std::net::SocketAddr,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Env {
    async fn new(secure: bool, routes: Router) -> (Self, std::net::SocketAddr) {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_dir = tmp.path().join("Plugins");
        let store_path = tmp.path().join("settings.json");
        let cat_path = tmp.path().join("catalogue.json");
        let mut security = crate::security::Security::load(tmp.path()).unwrap();
        security.insecure_fixture = !secure;
        let shared = Arc::new(Mutex::new(Host {
            security,
            plugins: Vec::new(),
            profile: Profile {
                name: "Default".into(),
                keys: Default::default(),
            },
            store: Store::load(&store_path).unwrap(),
            store_path,
            computer_name: "Test Mac".into(),
            decks: HashMap::new(),
            connections: HashMap::new(),
            inspectors: HashMap::new(),
            releases: None,
            desktop: Default::default(),
        }));
        let mut tasks = Vec::new();
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http.local_addr().unwrap();
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(http, routes).await;
        }));
        let plugin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plugin_port = plugin_listener.local_addr().unwrap().port();
        let plugin_app = Router::new()
            .route("/", get(plugin_upgrade))
            .with_state(shared.clone());
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(plugin_listener, plugin_app).await;
        }));
        let installer = Arc::new(Installer::new(
            plugin_dir.clone(),
            plugin_port,
            CatalogueSource::File(cat_path.clone()),
        ));
        let phone_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let phone_addr = phone_listener.local_addr().unwrap();
        let phone_app = Router::new()
            .route("/v0", get(phone_upgrade_with_installer))
            .with_state((shared.clone(), installer.clone(), "http".into()));
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(
                phone_listener,
                phone_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        }));
        (
            Self {
                _tmp: tmp,
                shared,
                installer,
                plugin_dir,
                cat_path,
                phone_addr,
                tasks,
            },
            http_addr,
        )
    }
    fn write_cat(&self, id: &str, version: &str, url: &str, sha: &str, size: usize) {
        fs::write(
            &self.cat_path,
            catalogue_json(json!([fixture_entry(
                id,
                version,
                url,
                sha,
                size,
                json!([std::env::consts::OS]),
                "nodejs"
            )])),
        )
        .unwrap();
    }
    async fn finish(self) {
        self.installer.stop_all().await;
        for t in self.tasks {
            t.abort();
        }
    }
}
async fn wait_connected(shared: &Arc<Mutex<Host>>, id: &str, want: bool) {
    // Up to 20 s: a Node plugin's first start can take seconds on a loaded CI machine (Windows runners especially).
    for _ in 0..400 {
        if shared.lock().await.connections.contains_key(id) == want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("plugin {id} connected != {want}");
}
type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn next_json(ws: &mut Ws, secs: u64) -> Option<Value> {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(secs), ws.next()).await {
            Err(_) => return None,
            Ok(None) | Ok(Some(Err(_))) | Ok(Some(Ok(Message::Close(_)))) => {
                return Some(json!({"closed":true}));
            }
            Ok(Some(Ok(Message::Text(t)))) => return Some(serde_json::from_str(&t).unwrap()),
            Ok(Some(Ok(_))) => continue,
        }
    }
}

/// A slow install must not freeze the phone socket: progress keeps flowing, other requests are
/// answered meanwhile, and revoking the device closes the socket before the install ends.
#[tokio::test]
async fn slow_install_keeps_phone_socket_responsive_and_revocable() {
    let id = "com.duodeck.slow";
    let (zip, sha) = build_plugin_zip_with(id, "1.0.0", 700 * 1024, true);
    let bytes = zip.clone();
    let routes = Router::new().route(
        "/slow.zip",
        get(move || {
            let b = bytes.clone();
            async move { throttled(b, 100 * 1024, 300) }
        }),
    );
    let (env, http) = Env::new(true, routes).await;
    env.write_cat(
        id,
        "1.0.0",
        &format!("http://{http}/slow.zip"),
        &sha,
        zip.len(),
    );
    let code = env.shared.lock().await.security.pair();

    let (mut ws, _) = connect_async(format!("ws://{}/v0", env.phone_addr))
        .await
        .unwrap();
    let (res, _) = send_req(
        &mut ws,
        1,
        "pair.claim",
        json!({"code":code,"deviceId":"slowdev","deviceName":"Phone"}),
    )
    .await;
    let token = res["result"]["token"].clone();
    let (res, _) = send_req(
        &mut ws,
        2,
        "hello",
        json!({"app":"t","version":"1","deviceId":"slowdev","deviceName":"Phone","token":token}),
    )
    .await;
    assert_eq!(res["ok"], true, "{res}");

    ws.send(Message::Text(
        json!({"id":10,"type":"plugin.install","params":{"id":id}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    // Progress frames arrive while the download is still running.
    let mut progress = 0;
    while progress < 2 {
        let v = next_json(&mut ws, 5).await.expect("no progress frame");
        assert!(
            v.get("id") != Some(&json!(10)),
            "install finished before progress was seen: {v}"
        );
        if v["type"] == "plugin.progress" && v["data"]["stage"] == "downloading" {
            progress += 1;
        }
    }
    // Another request is answered during the install (it used to queue behind it).
    ws.send(Message::Text(
        json!({"id":11,"type":"plugin.list","params":{}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    loop {
        let v = next_json(&mut ws, 5)
            .await
            .expect("plugin.list not answered during install");
        assert!(
            v.get("id") != Some(&json!(10)),
            "install finished before plugin.list answered"
        );
        if v.get("id") == Some(&json!(11)) {
            assert_eq!(v["ok"], true);
            break;
        }
    }
    // Revocation closes the socket mid-install.
    env.shared.lock().await.security.revoke("slowdev").unwrap();
    loop {
        let v = next_json(&mut ws, 5)
            .await
            .expect("socket was not closed on revoke");
        assert!(
            v.get("id") != Some(&json!(10)),
            "install finished before revoke closed the socket"
        );
        if v["closed"] == true {
            break;
        }
    }
    // The started install is not aborted: it completes in the background.
    for _ in 0..100 {
        if env
            .shared
            .lock()
            .await
            .plugins
            .iter()
            .any(|p| p.manifest.uuid == id)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        env.shared
            .lock()
            .await
            .plugins
            .iter()
            .any(|p| p.manifest.uuid == id)
    );
    wait_connected(&env.shared, id, true).await;
    env.finish().await;
}

/// An update re-registers cleanly (old socket cleanup must not drop the new connection), and a
/// failed launch restores the previous bundle and restarts it.
#[tokio::test]
async fn update_reconnects_and_failed_update_rolls_back() {
    let id = "com.duodeck.rollback";
    let (v1, sha1) = build_plugin_zip(id, "1.0.0");
    let (v2, sha2) = build_plugin_zip(id, "2.0.0");
    let (bad, sha_bad) = build_plugin_zip_with(id, "3.0.0", 0, false);
    let (b1, b2, bb) = (v1.clone(), v2.clone(), bad.clone());
    let routes = Router::new()
        .route(
            "/v1.zip",
            get(move || {
                let b = b1.clone();
                async move { b }
            }),
        )
        .route(
            "/v2.zip",
            get(move || {
                let b = b2.clone();
                async move { b }
            }),
        )
        .route(
            "/bad.zip",
            get(move || {
                let b = bb.clone();
                async move { b }
            }),
        );
    let (env, http) = Env::new(false, routes).await;
    let url = |n: &str| format!("http://{http}/{n}.zip");
    env.write_cat(id, "1.0.0", &url("v1"), &sha1, v1.len());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ok = env
        .installer
        .handle_install(&env.shared, &tx, &json!({"id":id}))
        .await;
    assert!(ok.is_ok(), "{:?}", ok.err().map(|e| e.message));
    wait_connected(&env.shared, id, true).await;

    env.write_cat(id, "2.0.0", &url("v2"), &sha2, v2.len());
    env.installer
        .handle_update(&env.shared, &tx, &json!({"id":id}))
        .await
        .map_err(|e| e.message)
        .unwrap();
    wait_connected(&env.shared, id, true).await;
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(
        env.shared.lock().await.connections.contains_key(id),
        "old socket cleanup dropped the new connection"
    );

    env.write_cat(id, "3.0.0", &url("bad"), &sha_bad, bad.len());
    let err = env
        .installer
        .handle_update(&env.shared, &tx, &json!({"id":id}))
        .await
        .expect_err("update to an unlaunchable bundle must fail");
    assert_eq!(err.code, "install_failed", "{}", err.message);
    let bundle = env.plugin_dir.join(format!("{id}.sdPlugin"));
    let manifest: Value =
        serde_json::from_slice(&fs::read(bundle.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["Version"], "2.0.0",
        "previous bundle was not restored"
    );
    let leftovers: Vec<_> = fs::read_dir(&env.plugin_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".backup") || n.starts_with(".staging"))
        .collect();
    assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    assert_eq!(
        env.shared
            .lock()
            .await
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == id)
            .unwrap()
            .manifest
            .version,
        "2.0.0"
    );
    wait_connected(&env.shared, id, true).await;
    env.finish().await;
}

/// Sends `bytes` the way the phone does: start, 1 MiB chunks, then the side-load request.
async fn sideload(
    env: &Env,
    tx: &crate::host::Sender,
    bytes: &[u8],
    announced: &str,
    replace: bool,
) -> std::result::Result<Value, ApiError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let start = env
        .installer
        .handle_upload_start(tx, &json!({"sizeBytes": bytes.len(), "sha256": announced}))
        .await?;
    let id = start["uploadId"].clone();
    let mut offset = 0;
    for chunk in bytes.chunks(sideload::CHUNK_BYTES) {
        let sent = env
            .installer
            .handle_upload_chunk(
                tx,
                &json!({"uploadId": id, "offset": offset, "data": STANDARD.encode(chunk)}),
            )
            .await?;
        offset += chunk.len();
        assert_eq!(sent["received"], offset);
    }
    env.installer
        .handle_sideload(
            &env.shared,
            tx,
            &json!({"uploadId": id, "sha256": announced, "replace": replace}),
        )
        .await
}

#[tokio::test]
async fn an_uploaded_plugin_file_installs_is_marked_replaces_and_removes() {
    let id = "com.example.side";
    // More than one chunk, so ordering and the running hash are exercised.
    let (v1, sha1) = build_plugin_zip_with(id, "1.0.0", sideload::CHUNK_BYTES + 7, true);
    let (v2, sha2) = build_plugin_zip(id, "2.0.0");
    let (env, _http) = Env::new(false, Router::new()).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

    let done = sideload(&env, &tx, &v1, &sha1, false)
        .await
        .map_err(|e| e.message)
        .unwrap();
    assert_eq!(done["id"], id);
    assert_eq!(done["sha256"], sha1);
    assert_eq!(done["sideloaded"], true);
    assert_eq!(done["updated"], false);
    wait_connected(&env.shared, id, true).await;
    let listed = env.shared.lock().await.plugin_list();
    let entry = listed.iter().find(|p| p["id"] == id).unwrap();
    assert_eq!(entry["sideloaded"], true);
    assert_eq!(entry["sha256"], sha1);

    let again = sideload(&env, &tx, &v2, &sha2, false).await;
    assert_eq!(again.unwrap_err().code, "already_installed");
    let replaced = sideload(&env, &tx, &v2, &sha2, true)
        .await
        .map_err(|e| e.message)
        .unwrap();
    assert_eq!(replaced["updated"], true);
    assert_eq!(replaced["version"], "2.0.0");
    wait_connected(&env.shared, id, true).await;

    env.installer
        .handle_remove(&env.shared, &tx, &json!({"id": id}))
        .await
        .map_err(|e| e.message)
        .unwrap();
    let left: Vec<_> = fs::read_dir(&env.plugin_dir).unwrap().flatten().collect();
    assert!(left.is_empty(), "leftovers: {left:?}");
    env.finish().await;
}

#[tokio::test]
async fn bad_uploads_are_refused_and_leave_nothing_behind() {
    let (env, _http) = Env::new(false, Router::new()).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (other, _rx2) = tokio::sync::mpsc::unbounded_channel();
    let code = |r: std::result::Result<Value, ApiError>| r.unwrap_err().code;

    let (zip, sha) = build_plugin_zip("com.example.side", "1.0.0");
    assert_eq!(
        code(sideload(&env, &tx, &zip, &"0".repeat(64), false).await),
        "checksum_mismatch"
    );
    let (slip, slip_sha) = build_zip_slip_archive();
    assert_eq!(
        code(sideload(&env, &tx, &slip, &slip_sha, false).await),
        "invalid_plugin"
    );
    assert!(!env.plugin_dir.join("escape.txt").exists());
    assert!(!env.plugin_dir.parent().unwrap().join("escape.txt").exists());
    let (ours, ours_sha) = build_plugin_zip("com.duodeck.fake", "1.0.0");
    assert_eq!(
        code(sideload(&env, &tx, &ours, &ours_sha, false).await),
        "invalid_plugin"
    );
    let big = json!({"sizeBytes": sideload::MAX_UPLOAD_BYTES + 1, "sha256": sha});
    assert_eq!(
        code(env.installer.handle_upload_start(&tx, &big).await),
        "too_large"
    );

    // Another connection cannot touch an upload, and a wrong offset ends it.
    let start = json!({"sizeBytes": zip.len(), "sha256": sha});
    let upload = env
        .installer
        .handle_upload_start(&tx, &start)
        .await
        .map_err(|e| e.message)
        .unwrap()["uploadId"]
        .clone();
    let wrong = json!({"uploadId": upload, "offset": 5, "data": "AAAA"});
    assert_eq!(
        code(env.installer.handle_upload_chunk(&other, &wrong).await),
        "not_found"
    );
    assert_eq!(
        code(env.installer.handle_upload_chunk(&tx, &wrong).await),
        "invalid_request"
    );
    assert_eq!(
        code(env.installer.handle_upload_chunk(&tx, &wrong).await),
        "not_found"
    );
    let left: Vec<_> = fs::read_dir(&env.plugin_dir).unwrap().flatten().collect();
    assert!(left.is_empty(), "leftovers: {left:?}");
    env.finish().await;
}

#[test]
fn extraction_is_capped_by_actual_bytes_and_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        for n in 0..3 {
            zip.start_file(format!("f{n}.bin"), opts).unwrap();
            zip.write_all(&vec![0u8; 4096]).unwrap();
        }
        zip.finish().unwrap();
    }
    let archive = tmp.path().join("a.zip");
    fs::write(&archive, buf.into_inner()).unwrap();
    assert!(extract_zip_limited(&archive, &tmp.path().join("ok"), 3 * 4096, 3).is_ok());
    let too_big =
        extract_zip_limited(&archive, &tmp.path().join("big"), 3 * 4096 - 1, 3).unwrap_err();
    assert!(format!("{too_big}").contains("expands beyond"));
    let too_many =
        extract_zip_limited(&archive, &tmp.path().join("many"), u64::MAX / 2, 2).unwrap_err();
    assert!(format!("{too_many}").contains("too many entries"));
}

#[test]
fn entries_stay_inside_and_old_windows_names_become_folders() {
    assert_eq!(
        entry_path("com.x.sdPlugin\\bin\\a.js"),
        Some(PathBuf::from("com.x.sdPlugin/bin/a.js"))
    );
    assert_eq!(entry_path("a/b..c"), Some(PathBuf::from("a/b..c")));
    for bad in [
        "../a",
        "a/../../b",
        "a\\..\\..\\b",
        "/etc/a",
        "\\\\host\\a",
        "C:\\a",
        "a\0b",
    ] {
        assert_eq!(entry_path(bad), None, "{bad}");
    }
}

#[test]
fn revoking_plugin_tokens_forgets_only_that_plugin() {
    let a = super::issue_plugin_token("com.test.a");
    let b = super::issue_plugin_token("com.test.b");
    super::revoke_plugin_tokens("com.test.a");
    assert_eq!(super::resolve_plugin_token(&a), None);
    assert_eq!(
        super::resolve_plugin_token(&b).as_deref(),
        Some("com.test.b")
    );
}
