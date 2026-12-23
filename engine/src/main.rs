mod activity;
mod apps;
mod builtins;
mod computer;
mod cpace;
mod declared;
mod desktop;
mod dials;
mod host;
mod input;
mod inspector;
mod install;
mod knobs;
mod model;
mod obs;
mod screen;
mod security;
mod tiles;
mod trust;
use anyhow::{Context, Result, bail};
use axum::{
    Router,
    extract::{
        ConnectInfo, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::IntoResponse,
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use host::Host;
use install::{Installer, catalogue::CatalogueSource};
use model::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, mpsc},
};

type Shared = Arc<Mutex<Host>>;
#[tokio::main]
async fn main() -> Result<()> {
    let started = std::time::Instant::now();
    let mut base = default_data_dir()?;
    let mut plugin_dir: Option<PathBuf> = None;
    let mut profile_arg: Option<PathBuf> = None;
    let mut store_arg: Option<PathBuf> = None;
    let mut listen = "0.0.0.0:7878".to_owned();
    let mut mdns = true;
    let mut insecure_dev = false;
    let mut pair_host = None;
    let mut log_to_file = false;
    // Developer override (unsigned file or URL); otherwise the signed remote catalogue, see below.
    let mut catalogue_source = env::var("DUODECK_CATALOGUE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| CatalogueSource::from_arg(&s));
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => {
                plugin_dir = Some(args.next().context("--plugins requires a path")?.into())
            }
            "--profile" => {
                profile_arg = Some(args.next().context("--profile requires a path")?.into());
            }
            "--settings" => {
                store_arg = Some(args.next().context("--settings requires a path")?.into())
            }
            "--catalogue" => {
                catalogue_source = Some(CatalogueSource::from_arg(
                    &args.next().context("--catalogue requires a path or URL")?,
                ));
            }
            "--listen" => listen = args.next().context("--listen requires an address")?,
            "--no-mdns" => mdns = false,
            // Launch agents cannot expand `~`, so the engine redirects its own output.
            "--log" => log_to_file = true,
            "--insecure-dev" => insecure_dev = true,
            // Run by the engine itself (trust.rs): what a fresh process sees, then exit.
            trust::PROBE_ARG => {
                println!("{}", computer::accessibility_now());
                return Ok(());
            }
            "--data-dir" => base = args.next().context("--data-dir requires a path")?.into(),
            "--pair-host" => {
                pair_host = Some(args.next().context("--pair-host requires a LAN hostname")?)
            }
            "--help" | "-h" => {
                println!(
                    "duodeck-engine [--plugins DIR] [--profile FILE] [--settings FILE] [--catalogue PATH|URL] [--listen IP:PORT] [--no-mdns] [--log] [--insecure-dev] [--data-dir DIR] [--pair-host HOST]"
                );
                return Ok(());
            }
            _ => bail!("unknown argument: {arg}"),
        }
    }
    // Defaults derive from the data directory, so `--data-dir` moves everything
    // unless a path was given explicitly.
    let explicit_profile = profile_arg.is_some();
    let plugin_dir = plugin_dir.unwrap_or_else(|| base.join("Plugins"));
    let profile_path = profile_arg.unwrap_or_else(|| base.join("profile.json"));
    let store_path = store_arg.unwrap_or_else(|| base.join("settings.json"));
    if log_to_file {
        redirect_output(&base.join("Logs/engine.log"))?;
    }
    // Take the port before touching the data directory. Two engines can start at once (launchd and the
    // menu-bar app); the one that loses must exit before it writes an identity or engine id of its own over
    // the winner's, which would only show at the next restart, as a changed certificate.
    let phone_listener = bind_phones(&listen, PORT_WAIT)
        .await
        .with_context(|| format!("cannot listen on {listen}; is DuoDeck already running?"))?;
    // Next the control endpoint, so the menu-bar app hears "starting" while the rest loads.
    let control = desktop::serve(&base.join("control.json")).await?;
    let mut security = security::Security::load(&base)?;
    apps::init(&base);
    input::warm();
    computer::accessibility(); // start the background sampler before any phone connects
    screen::screen_recording(); // start the Screen Recording permission sampler
    let (tls, fingerprint) = security::certificate(&base).await?;
    security.set_fingerprint(&fingerprint)?;
    let plugins = Plugin::discover(&plugin_dir)?;
    let profile = if explicit_profile || profile_path.exists() {
        Profile::load(&profile_path, &plugins)?
    } else {
        Profile {
            name: "Default".into(),
            keys: Default::default(),
        }
    };
    let store = Store::load(&store_path)?;
    store.save(&store_path)?;
    let computer_name =
        env::var("DUODECK_COMPUTER_NAME").unwrap_or_else(|_| friendly_computer_name());
    let engine_id = store.engine_id.clone();
    let plugin_listener = TcpListener::bind("127.0.0.1:0").await?;
    let plugin_port = plugin_listener.local_addr()?.port();
    let phone_address = phone_listener.local_addr()?;
    let phone_port = phone_address.port();
    let catalogue_source =
        catalogue_source.unwrap_or_else(|| match install::remote::pinned_key() {
            Some(key) => CatalogueSource::Signed(Arc::new(install::remote::SignedCatalogue::new(
                key,
                install::remote::CATALOGUE_URL.to_owned(),
                base.join("Catalogue"),
            ))),
            None => CatalogueSource::Embedded,
        });
    // Update pushes (`engine` / `app` blocks) are read only from the signed catalogue.
    let releases = match &catalogue_source {
        CatalogueSource::Signed(signed) => Some(signed.clone()),
        _ => None,
    };
    let shared = Arc::new(Mutex::new(Host {
        security,
        plugins: plugins.clone(),
        profile,
        store,
        store_path,
        computer_name: computer_name.clone(),
        decks: HashMap::new(),
        connections: HashMap::new(),
        inspectors: HashMap::new(),
        releases,
        desktop: Default::default(),
    }));
    tokio::spawn(knobs::run(
        shared.clone(),
        knobs::core_audio(),
        knobs::mac_brightness(),
    ));
    tokio::spawn(tiles::run(
        shared.clone(),
        tiles::system_source(),
        tiles::Timing::default(),
    ));
    let plugin_app = Router::new()
        .route("/", get(plugin_upgrade))
        .with_state(shared.clone());
    tokio::spawn(async move { axum::serve(plugin_listener, plugin_app).await });
    let installer = Arc::new(Installer::new(plugin_dir, plugin_port, catalogue_source));
    if let CatalogueSource::Signed(signed) = &installer.catalogue_source {
        signed.clone().spawn_refresh(installer.client.clone());
    }
    let plugin_count = plugins.len();
    // Starting a process blocks until macOS has checked its binary, which takes a while for a Node that
    // an update has just replaced. Phones and the menu-bar app do not wait for it.
    let launching = tokio::task::spawn_blocking({
        let installer = installer.clone();
        move || tokio::runtime::Handle::current().block_on(installer.launch_all(&plugins))
    });
    let advertisement = mdns
        .then(|| advertise(&computer_name, &engine_id, &fingerprint, phone_port))
        .and_then(|daemon| {
            daemon
                .inspect_err(|e| eprintln!("Bonjour is off: {e:#}"))
                .ok()
        });
    let scheme = if insecure_dev { "http" } else { "https" };
    control.ready(desktop::Ready {
        shared: shared.clone(),
        host: pair_host,
        port: phone_port,
        fingerprint,
    });
    tokio::spawn(trust::run());
    eprintln!(
        "DuoDeck {engine_id}: {}://{phone_address}/v0; plugin host 127.0.0.1:{plugin_port}; {plugin_count} plugin(s); ready in {} ms",
        if insecure_dev { "ws" } else { "wss" },
        started.elapsed().as_millis()
    );
    let app = Router::new()
        .route("/v0", get(phone_upgrade_with_installer))
        .with_state((shared.clone(), installer.clone(), scheme.to_owned()))
        .merge(
            Router::new()
                .route("/inspector/{token}/{*path}", get(inspector::asset))
                .route("/inspector-socket/{token}", get(inspector::upgrade))
                .with_state(shared),
        );
    // Drop the listener on Ctrl-C even if phones keep their sockets open.
    let result = tokio::select! {
        result = async {
            if insecure_dev { axum::serve(phone_listener, app.into_make_service_with_connect_info::<SocketAddr>()).await }
            else { axum_server::from_tcp_rustls(phone_listener.into_std()?, tls)?.serve(app.into_make_service_with_connect_info::<SocketAddr>()).await }
        } => result,
        _ = shutdown_signal() => Ok(()),
    };
    control.close();
    // Explicitly reap child processes; no plugins survive a normal engine shutdown.
    let _ = launching.await;
    installer.stop_all().await;
    if let Some(Ok(goodbye)) = advertisement.map(|daemon| daemon.shutdown()) {
        let _ = goodbye.recv_timeout(std::time::Duration::from_millis(500));
    }
    if let Err(e) = &result {
        eprintln!("Phone server: {e}");
    }
    // Returning would drop the runtime, which waits for every blocking call still running (a DNS lookup
    // takes up to 30 s offline), and launchd starts the next engine only once this one is gone.
    std::process::exit(i32::from(result.is_err()))
}
/// How long a starting engine waits for the one it replaces to let go of the port. Giving up at once
/// makes launchd wait out its 10 s throttle before the next try.
const PORT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
async fn bind_phones(listen: &str, wait: std::time::Duration) -> std::io::Result<TcpListener> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match TcpListener::bind(listen).await {
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrInUse
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            result => return result,
        }
    }
}
/// Bonjour. A failure leaves the engine running: the QR code carries the address.
fn advertise(
    computer_name: &str,
    engine_id: &str,
    fingerprint: &str,
    port: u16,
) -> Result<mdns_sd::ServiceDaemon> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let service = mdns_sd::ServiceInfo::new(
        "_duodeck._tcp.local.",
        &format!("DuoDeck {}", &engine_id[..8]),
        &format!("duodeck-{engine_id}.local."),
        "",
        port,
        bonjour_txt(computer_name, engine_id, fingerprint),
    )?
    .enable_addr_auto();
    daemon.register(service)?;
    Ok(daemon)
}
#[cfg(test)]
async fn phone_upgrade(State(shared): State<Shared>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.max_message_size(PHONE_MAX_MESSAGE)
        .on_upgrade(move |socket| {
            phone_socket(
                shared,
                None,
                "http://127.0.0.1".into(),
                PHONE_IDLE_TIMEOUT,
                IpAddr::from([127, 0, 0, 1]),
                socket,
            )
        })
}
#[cfg(test)]
async fn phone_upgrade_short_idle(
    State(shared): State<Shared>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| {
        phone_socket(
            shared,
            None,
            "http://127.0.0.1".into(),
            std::time::Duration::from_millis(600),
            IpAddr::from([127, 0, 0, 1]),
            socket,
        )
    })
}
async fn phone_upgrade_with_installer(
    State((shared, installer, scheme)): State<(Shared, Arc<Installer>, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let authority = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1");
    let origin = format!("{scheme}://{authority}");
    ws.max_message_size(PHONE_MAX_MESSAGE)
        .on_upgrade(move |socket| {
            phone_socket(
                shared,
                Some(installer),
                origin,
                PHONE_IDLE_TIMEOUT,
                peer.ip().to_canonical(),
                socket,
            )
        })
}
async fn plugin_upgrade(
    State(shared): State<Shared>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    // Real plugins are local processes and send no Origin; a browser page always does. Refusing it
    // stops a web page from scanning 127.0.0.1 ports and registering as a plugin.
    if headers.contains_key("origin") {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(8 * 1024 * 1024)
        .on_upgrade(move |socket| plugin_socket(shared, socket))
        .into_response()
}
/// Plugins may store up to 8 MiB of settings and the phone echoes them in `slots.show`; 64 KiB bricked a
/// connection as soon as a plugin saved an image. Everything but `hello`/`pair.claim` is authenticated.
const PHONE_MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_PLUGIN_REQUESTS_IN_FLIGHT: usize = 4;
const PHONE_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
/// Dead-peer write timeout for the dedicated phone WebSocket writer task (applies to all frames).
const PHONE_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

enum Outgoing {
    Text(String),
    Pong(axum::body::Bytes),
    Close,
}

enum ScreenCmd {
    Start {
        sgen: u16,
        id: Value,
        cfg: screen::StreamConfig,
        device: String,
    },
    Stop {
        id: Option<Value>,
    },
    Keyframe,
    PollRecovery(u16),
    Dead(u16),
}

async fn phone_socket(
    shared: Shared,
    installer: Option<Arc<Installer>>,
    origin: String,
    idle_timeout: std::time::Duration,
    peer: IpAddr,
    socket: WebSocket,
) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<Outgoing>();
    let (swap_video_tx, mut swap_video_rx) =
        mpsc::unbounded_channel::<Option<(u16, mpsc::Receiver<Vec<u8>>)>>();
    let (screen_cmd_tx, mut screen_cmd_rx) = mpsc::unbounded_channel::<ScreenCmd>();
    // Decoupled from `screen_cmd_tx` so dropping `screen_cmd_tx` ends `screen_worker` immediately
    // even if `writer_task` is still alive (R3-2).
    let (recovery_tx, mut recovery_rx) = mpsc::unbounded_channel::<u16>();
    let (writer_done_tx, mut writer_done_rx) = tokio::sync::oneshot::channel::<()>();
    let latest_sgen = Arc::new(std::sync::atomic::AtomicU16::new(0));

    // Dedicated WebSocket writer task (N2): prioritizes control/pong over video, enforces a uniform
    // dead-peer timeout on all sends, and is aborted immediately on revocation so `source.next()` and
    // `revoked` are never stalled by socket writes.
    let mut writer_task = tokio::spawn(async move {
        let mut active_video: Option<(u16, mpsc::Receiver<Vec<u8>>)> = None;
        loop {
            tokio::select! {
                biased;
                msg = ctrl_rx.recv() => match msg {
                    Some(Outgoing::Text(text)) => {
                        if !matches!(tokio::time::timeout(PHONE_WRITE_TIMEOUT, sink.send(Message::Text(text.into()))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(Outgoing::Pong(p)) => {
                        if !matches!(tokio::time::timeout(PHONE_WRITE_TIMEOUT, sink.send(Message::Pong(p))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(Outgoing::Close) => {
                        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), sink.send(Message::Close(None))).await;
                        break;
                    }
                    None => break,
                },
                swap = swap_video_rx.recv() => match swap {
                    Some(next) => active_video = next,
                    None => break,
                },
                frame = async {
                    match &mut active_video {
                        Some((_, vrx)) => vrx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match frame {
                    Some(video) => {
                        let sgen = active_video.as_ref().map(|(g, _)| *g).unwrap_or(0);
                        if !matches!(tokio::time::timeout(PHONE_WRITE_TIMEOUT, sink.send(Message::Binary(video.into()))).await, Ok(Ok(()))) {
                            break;
                        }
                        let _ = recovery_tx.send(sgen);
                    }
                    None => {
                        active_video = None;
                    }
                },
            }
        }
        let _ = writer_done_tx.send(());
    });

    // Sequential per-session screen worker (N1, N3, N4, N7, N10, R3-2): serializes start/stop/teardown
    // per session and per device_id across sockets, drops sessions exclusively in spawn_blocking,
    // checks terminal state on start completion, and installs a fresh video channel per stream.
    let worker_tx = tx.clone();
    let worker_swap_tx = swap_video_tx.clone();
    let worker_latest_sgen = latest_sgen.clone();
    let screen_worker = tokio::spawn(async move {
        let mut current: Option<screen::ScreenSession> = None;
        let (dead_tx, mut dead_rx) = mpsc::unbounded_channel::<u16>();
        async fn drop_serialized(old: screen::ScreenSession) {
            let lock = screen::device_lock(&old.device_id);
            let _guard = lock.lock().await;
            let _ = tokio::task::spawn_blocking(move || drop(old)).await;
        }
        loop {
            let cmd = tokio::select! {
                biased;
                cmd = screen_cmd_rx.recv() => match cmd {
                    Some(c) => c,
                    None => break,
                },
                Some(sgen) = dead_rx.recv() => ScreenCmd::Dead(sgen),
                Some(sgen) = recovery_rx.recv() => ScreenCmd::PollRecovery(sgen),
            };
            match cmd {
                ScreenCmd::Start {
                    sgen,
                    id,
                    cfg,
                    device,
                } => {
                    let _ = worker_swap_tx.send(None);
                    if let Some(old) = current.take() {
                        drop_serialized(old).await;
                    }
                    if worker_latest_sgen.load(Ordering::Acquire) != sgen {
                        let _ = worker_tx.send(json!({"id":id,"ok":false,"error":{"code":"cancelled","message":"screen start superseded"}}));
                        continue;
                    }
                    // Hold per-device lock across start so a quick reconnect waits for prior socket teardown (R3-2).
                    let lock = screen::device_lock(&device);
                    let _dev_guard = lock.lock().await;
                    if worker_latest_sgen.load(Ordering::Acquire) != sgen {
                        let _ = worker_tx.send(json!({"id":id,"ok":false,"error":{"code":"cancelled","message":"screen start superseded"}}));
                        continue;
                    }
                    let jtx = worker_tx.clone();
                    let dtx = dead_tx.clone();
                    let started = tokio::task::spawn_blocking(move || {
                        screen::ScreenSession::start(&device, sgen, &cfg, jtx, dtx)
                    })
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
                    match started {
                        Ok((stream, video_rx)) => {
                            if worker_latest_sgen.load(Ordering::Acquire) != sgen {
                                let _ = tokio::task::spawn_blocking(move || drop(stream)).await;
                                let _ = worker_tx.send(json!({"id":id,"ok":false,"error":{"code":"cancelled","message":"screen start superseded"}}));
                            } else if let Some((code, msg)) = stream.terminal_error() {
                                let _ = tokio::task::spawn_blocking(move || drop(stream)).await;
                                let _ = worker_tx.send(
                                    json!({"id":id,"ok":false,"error":{"code":code,"message":msg}}),
                                );
                            } else {
                                let _ = worker_tx.send(
                                    json!({"id":id,"ok":true,"result":stream.start_result()}),
                                );
                                let _ = worker_swap_tx.send(Some((sgen, video_rx)));
                                current = Some(stream);
                            }
                        }
                        Err(e) => {
                            let code = e
                                .downcast_ref::<security::CodedError>()
                                .map_or("stream_failed", |c| c.code);
                            let _ = worker_tx.send(json!({"id":id,"ok":false,"error":{"code":code,"message":e.to_string()}}));
                        }
                    }
                }
                ScreenCmd::Stop { id } => {
                    let _ = worker_swap_tx.send(None);
                    if let Some(old) = current.take() {
                        drop_serialized(old).await;
                    }
                    if let Some(id) = id {
                        let _ =
                            worker_tx.send(json!({"id":id,"ok":true,"result":{"stopped":true}}));
                    }
                }
                ScreenCmd::Keyframe => {
                    if let Some(stream) = &current {
                        stream.request_keyframe();
                    }
                }
                ScreenCmd::PollRecovery(sgen) => {
                    if let Some(stream) = &current
                        && stream.stream_gen == sgen
                    {
                        stream.poll_recovery();
                    }
                }
                ScreenCmd::Dead(sgen) => {
                    if current.as_ref().is_some_and(|s| s.stream_gen == sgen) {
                        let _ = worker_swap_tx.send(None);
                        if let Some(old) = current.take() {
                            drop_serialized(old).await;
                        }
                    }
                }
            }
        }
        let _ = worker_swap_tx.send(None);
        if let Some(old) = current.take() {
            drop_serialized(old).await;
        }
    });

    let session = uuid::Uuid::new_v4().to_string();
    let mut identity: Option<(String, String)> = None;
    let mut revoked = shared.lock().await.security.changed.subscribe();
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(15));
    tokio::pin!(deadline);
    // The phone pings every 15 s; a socket silent for 45 s is a dead one (no FIN after leaving Wi-Fi).
    let idle = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle);
    let mut monitor = tokio::time::interval(std::time::Duration::from_secs(1));
    monitor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut watching = false;
    let mut last_info = Value::Null;
    let mut last_input = None;
    let mut last_input_error: Option<tokio::time::Instant> = None;
    let in_flight = Arc::new(AtomicUsize::new(0));
    loop {
        tokio::select! {
            biased;
            _ = &mut deadline, if identity.is_none() => break,
            result = revoked.changed() => {
                if result.is_err() || (identity.is_some() && !shared.lock().await.security.active(&session)) {
                    // Abort the writer immediately so a stalled TCP buffer never delays revocation (N2).
                    writer_task.abort();
                    break;
                }
            },
            _ = &mut writer_done_rx => break,
            _ = monitor.tick(), if watching => {
                let info = shared.lock().await.engine_info();
                if info != last_info {
                    let _ = tx.send(json!({"type":"engine.changed","data":info}));
                    last_info = info;
                }
                if let Some(at) = computer::last_input_at()
                    && last_input.is_none_or(|previous: u64| at.abs_diff(previous) >= 250) {
                    let _ = tx.send(json!({"type":"engine.activity","data":{"lastInputAt":at}}));
                    last_input = Some(at);
                }
            },
            _ = &mut idle => break,
            item = rx.recv() => match item {
                Some(v) => {
                    if v["type"] == host::CLOSE_SIGNAL {
                        let _ = ctrl_tx.send(Outgoing::Close);
                        break;
                    } else if ctrl_tx.send(Outgoing::Text(v.to_string())).is_err() {
                        break;
                    }
                }
                None => break,
            },
            frame = source.next() => {
                idle.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(p))) => {
                        if ctrl_tx.send(Outgoing::Pong(p)).is_err() { break; }
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => continue,
                };
                // Pointer/keyboard frames are the latency-critical path: no host lock, no `Value`.
                // A revoked session wakes the biased `revoked` branch first, so this check is exact.
                if identity.is_some() && input::looks_like_input(&text) && !revoked.has_changed().unwrap_or(true) {
                    match input::parse_frame(&text) {
                        Some(Ok(event)) => {
                            activity::input(&session, &event);
                            if matches!(input::submit(event), input::Submitted::AccessibilityRequired)
                                && last_input_error.is_none_or(|at: tokio::time::Instant| at.elapsed() > std::time::Duration::from_secs(3)) {
                                last_input_error = Some(tokio::time::Instant::now());
                                let _ = tx.send(json!({"type":"input.error","data":{"code":"accessibility_required","message":"Allow DuoDeck under System Settings > Privacy & Security > Accessibility to control the pointer and keyboard"}}));
                            }
                            continue;
                        }
                        Some(Err(e)) => { eprintln!("Phone input event: {e}"); continue; }
                        None => {}
                    }
                }
                let authorized = identity.is_some() && shared.lock().await.security.active(&session);
                // The large cap is for authenticated settings echoes; pairing and hello are tiny.
                if !authorized && text.len() > 64 * 1024 { break; }
                let msg: Value = match serde_json::from_str(&text) { Ok(msg) => msg, Err(e) => { eprintln!("Invalid phone JSON: {e}"); continue; } };
                let kind = msg["type"].as_str().unwrap_or("");
                if !authorized && !matches!(kind, "hello" | "pair.claim" | "pair.request" | "pair.confirm" | "pair.finish" | "pair.cancel") {
                    let _ = ctrl_tx.send(Outgoing::Text(json!({"id":msg["id"],"ok":false,"error":{"code":"unauthorized","message":"authenticated hello required"}}).to_string()));
                    let _ = ctrl_tx.send(Outgoing::Close);
                    break;
                }
                if identity.is_some() && !authorized { break; }
                if let Some(inst) = &installer
                    && Installer::is_request(kind)
                {
                    // Installs download for minutes: run them off this loop so progress frames,
                    // pings and revocation keep flowing. A started install is never aborted
                    // (a half-finished bundle swap is worse than a finished install the phone missed).
                    if in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_PLUGIN_REQUESTS_IN_FLIGHT {
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        if let Some(id) = msg.get("id") { let _ = tx.send(json!({"id":id,"ok":false,"error":{"code":"busy","message":"too many plugin requests in progress"}})); }
                        continue;
                    }
                    let (inst, shared, tx, msg, identified, in_flight) = (inst.clone(), shared.clone(), tx.clone(), msg.clone(), identity.is_some(), in_flight.clone());
                    let working = activity::plugin_work(kind);
                    tokio::spawn(async move {
                        let _working = working;
                        inst.handle_request(&shared, &tx, identified, &msg).await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    });
                    continue;
                }
                if kind == "engine.apps" {
                    // A first scan takes a second or two: keep it off this loop (pings, input, revocation).
                    let Some(id) = msg.get("id").cloned() else { continue };
                    let refresh = msg["params"]["refresh"].as_bool().unwrap_or(false);
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let _ = tx.send(match apps::list(refresh).await {
                            Ok(result) => json!({"id":id,"ok":true,"result":result}),
                            Err(e) => json!({"id":id,"ok":false,"error":{"code":"apps_unavailable","message":format!("{e:#}")}}),
                        });
                    });
                    continue;
                }
                if kind == "app.icon" {
                    // Rendering runs a process: off this loop, as for engine.apps.
                    let Some(id) = msg.get("id").cloned() else { continue };
                    let params = msg["params"].clone();
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let _ = tx.send(match apps::icon(&params).await {
                            Ok(result) => json!({"id":id,"ok":true,"result":result}),
                            Err(e) => json!({"id":id,"ok":false,"error":{"code":e.code,"message":e.message}}),
                        });
                    });
                    continue;
                }
                if kind == "screen.start" {
                    let Some(id) = msg.get("id").cloned() else { continue };
                    let Some((device, _)) = identity.as_ref() else { continue };
                    let prev_gen = latest_sgen.load(Ordering::Acquire);
                    let sgen = prev_gen.wrapping_add(1).max(1);
                    latest_sgen.store(sgen, Ordering::Release);
                    match screen::StreamConfig::parse(&msg["params"]) {
                        Ok(cfg) => {
                            let _ = screen_cmd_tx.send(ScreenCmd::Start {
                                sgen,
                                id,
                                cfg,
                                device: device.clone(),
                            });
                        }
                        Err(e) => {
                            let _ = screen_cmd_tx.send(ScreenCmd::Stop { id: None });
                            let code = e.downcast_ref::<security::CodedError>().map_or("invalid_request", |c| c.code);
                            let _ = tx.send(json!({"id":id,"ok":false,"error":{"code":code,"message":e.to_string()}}));
                        }
                    }
                    continue;
                }
                if kind == "screen.stop" {
                    let prev_gen = latest_sgen.load(Ordering::Acquire);
                    latest_sgen.store(prev_gen.wrapping_add(1).max(1), Ordering::Release);
                    let _ = screen_cmd_tx.send(ScreenCmd::Stop { id: msg.get("id").cloned() });
                    continue;
                }
                if kind == "screen.keyframe" {
                    let _ = screen_cmd_tx.send(ScreenCmd::Keyframe);
                    if let Some(id) = msg.get("id") {
                        let _ = tx.send(json!({"id":id,"ok":true,"result":{"requested":true}}));
                    }
                    continue;
                }
                let result = if msg["type"] == "inspector.open" {
                    let mut host = shared.lock().await;
                    (|| -> Result<()> {
                        let (device, _) = identity.as_ref().context("send hello first")?;
                        let id = msg.get("id").context("inspector.open is a request")?;
                        let slot = msg["params"]["slotId"].as_str().context("slotId required")?;
                        let url = host.inspector_open(device, &session, slot, &origin)?;
                        let _ = tx.send(json!({"id":id,"ok":true,"result":{"url":url}}));
                        Ok(())
                    })()
                } else { phone_message(&shared,&tx,&session,&mut identity,peer,&msg).await };
                if result.is_ok() && matches!(msg["type"].as_str(),Some("engine.info"|"slots.show")) {
                    watching = true;
                    last_info = shared.lock().await.engine_info();
                }
                if let Err(e) = result {
                    if kind == "hello" && identity.is_none() {
                        let _ = ctrl_tx.send(Outgoing::Text(json!({"id":msg["id"],"ok":false,"error":{"code":"unauthorized","message":e.to_string()}}).to_string()));
                        let _ = ctrl_tx.send(Outgoing::Close);
                        break;
                    }
                    let code = e.downcast_ref::<security::CodedError>().map_or("invalid_request", |c| c.code);
                    if let Some(id) = msg.get("id") { let _ = tx.send(json!({"id":id,"ok":false,"error":{"code":code,"message":e.to_string()}})); }
                    else { eprintln!("Phone event: {e}"); }
                }
            }
        }
    }
    // Stop any active screen capture in spawn_blocking via screen_worker, and close writer.
    latest_sgen.fetch_add(1, Ordering::AcqRel);
    drop(screen_cmd_tx);
    drop(swap_video_tx);
    drop(ctrl_tx);
    // Let the writer drain a final error/close frame briefly, then abort if still running (R3-2).
    if tokio::time::timeout(std::time::Duration::from_millis(200), &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
    }
    drop(screen_worker); // detached on purpose: it drops any session in spawn_blocking
    // A phone that vanishes while it holds a modifier would leave it down on the computer.
    if identity.is_some() {
        input::release_modifiers();
    }
    activity::disconnected(&session);
    let mut h = shared.lock().await;
    h.security.disconnect(&session);
    if let Some((device, _)) = identity {
        h.remove_deck(&device, &session);
    }
}
async fn phone_message(
    shared: &Shared,
    tx: &host::Sender,
    session: &str,
    identity: &mut Option<(String, String)>,
    peer: IpAddr,
    msg: &Value,
) -> Result<()> {
    let mut host = shared.lock().await;
    let kind = msg["type"].as_str().unwrap_or("");
    if !matches!(
        kind,
        "hello" | "pair.claim" | "pair.request" | "pair.confirm" | "pair.finish" | "pair.cancel"
    ) && (identity.is_none() || !host.security.active(session))
    {
        bail!("authenticated hello required");
    }
    activity::event(session, kind, &msg["data"]);
    match kind {
        "pair.claim" => {
            if identity.is_some() {
                bail!("already authenticated");
            }
            let id = msg.get("id").context("pair.claim is a request")?;
            let result = host.security.claim(&msg["params"])?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":result}));
        }
        "pair.request" | "pair.confirm" | "pair.finish" | "pair.cancel" => {
            if identity.is_some() {
                bail!("already authenticated");
            }
            let id = msg
                .get("id")
                .with_context(|| format!("{kind} is a request"))?;
            let result = match kind {
                "pair.request" => host.security.request_pair(peer, &msg["params"])?,
                "pair.confirm" => host.security.confirm_pair(peer, &msg["params"])?,
                "pair.finish" => host.security.finish_pair(peer, &msg["params"])?,
                _ => {
                    json!({"cancelled":host.security.cancel_pair(msg["params"]["requestId"].as_str().unwrap_or(""))})
                }
            };
            let _ = tx.send(json!({"id":id,"ok":true,"result":result}));
        }
        "device.list" => {
            let id = msg.get("id").context("device.list is a request")?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":host.security.list()}));
        }
        "device.revoke" => {
            let id = msg.get("id").context("device.revoke is a request")?;
            desktop::revoke(
                &mut host,
                msg["params"]["deviceId"]
                    .as_str()
                    .context("deviceId required")?,
            )?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":{"removed":true}}));
        }
        "hello" => {
            let id = msg.get("id").context("hello is a request")?;
            if identity.is_some() {
                bail!("hello already received");
            }
            let p = &msg["params"];
            let device = p["deviceId"]
                .as_str()
                .filter(|d| !d.is_empty() && d.len() <= 128)
                .context("deviceId is required (1..128 bytes)")?;
            let name = p["deviceName"].as_str().context("deviceName is required")?;
            if !p["app"].is_string() || !p["version"].is_string() {
                bail!("app and version are required");
            }
            if name.is_empty() || name.len() > 128 {
                bail!("invalid deviceName");
            }
            host.security
                .authenticate(session, device, p["token"].as_str().unwrap_or(""))?;
            *identity = Some((device.to_owned(), name.to_owned()));
            let _ = tx.send(json!({"id":id,"ok":true,"result":{"engine":host::ENGINE_VERSION,"engineId":host.store.engine_id,"computerName":host.computer_name}}));
        }
        "deck.register" => {
            let (device, name) = identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("deck.register is a request")?;
            if !msg["params"]["posture"].is_string() {
                bail!("posture is required");
            }
            let geometry: Geometry = serde_json::from_value(msg["params"]["geometry"].clone())?;
            host.register_deck(device, session, name, geometry, tx.clone(), id.clone())?;
        }
        "update.check" => {
            identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("update.check is a request")?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":host.request_update_check()}));
        }
        "obs.connection" => {
            identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("obs.connection is a request")?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":crate::obs::connection()}));
        }
        "engine.info" => {
            identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("engine.info is a request")?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":host.engine_info()}));
        }
        "slots.show" => {
            let (device, name) = identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("slots.show is a request")?;
            host.show_slots(
                device,
                session,
                name,
                tx.clone(),
                &msg["params"],
                id.clone(),
            )?;
        }
        kind @ ("dial.rotate" | "dial.down" | "dial.up" | "strip.touch") => {
            let (device, _) = identity.as_ref().context("send hello first")?;
            host.dial_event(device, session, kind, &msg["data"])?;
        }
        kind @ ("slot.down" | "slot.up") => {
            let (device, _) = identity.as_ref().context("send hello first")?;
            let slot_id = msg["data"]["slotId"].as_str().context("slotId required")?;
            host.slot_event(device, session, slot_id, kind == "slot.down")?;
        }
        "slot.level" => {
            let (device, _) = identity.as_ref().context("send hello first")?;
            let id = msg.get("id").context("slot.level is a request")?;
            host.slot_level(device, session, &msg["params"])?;
            let _ = tx.send(json!({"id":id,"ok":true,"result":{}}));
        }
        kind @ ("key.down" | "key.up") => {
            let (device, _) = identity.as_ref().context("send hello first")?;
            let position = msg["data"]["position"]
                .as_u64()
                .context("position must be an unsigned integer")?
                as usize;
            host.key_event(device, session, position, kind == "key.down")?;
        }
        _ => bail!("unsupported request type"),
    }
    Ok(())
}
async fn plugin_socket(shared: Shared, socket: WebSocket) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let mut plugin_id: Option<String> = None;
    loop {
        tokio::select! {
            item = rx.recv() => match item { Some(v) => if sink.send(Message::Text(v.to_string().into())).await.is_err() { break; }, None => break },
            frame = source.next() => {
                let text = match frame { Some(Ok(Message::Text(text))) => text, Some(Ok(Message::Ping(p))) => { if sink.send(Message::Pong(p)).await.is_err() { break; } continue; }, Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break, _ => continue };
                let msg: Value = match serde_json::from_str(&text) { Ok(msg) => msg, Err(e) => { eprintln!("Invalid plugin JSON: {e}"); continue; } };
                let mut host = shared.lock().await;
                if let Some(id) = &plugin_id {
                    if let Err(e) = host.plugin_command(id,msg) { eprintln!("Plugin command: {e:#}"); }
                } else {
                    if msg["event"] != "registerPlugin" { break; }
                    // `uuid` is the per-launch token handed to the process, not the public manifest id.
                    let Some(id) = msg["uuid"].as_str().and_then(install::resolve_plugin_token) else { eprintln!("Plugin registration: unknown token"); break; };
                    let id = id.as_str();
                    if let Err(e) = host.plugin_registered(id,tx.clone()) { eprintln!("Plugin registration: {e}"); break; }
                    eprintln!("Registered plugin {id}");
                    plugin_id = Some(id.to_owned());
                }
            }
        }
    }
    if let Some(id) = plugin_id {
        let mut host = shared.lock().await;
        // A restarted plugin may already have registered a newer socket under this id.
        if host
            .connections
            .get(&id)
            .is_some_and(|current| current.same_channel(&tx))
        {
            host.connections.remove(&id);
        }
        eprintln!("Plugin disconnected: {id}");
    }
}

#[cfg(test)]
pub(crate) mod tests;

/// The name the user gave the computer (System Settings > General > About), not its network hostname.
fn friendly_computer_name() -> String {
    fn run(program: &str, args: &[&str]) -> Option<String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (output.status.success() && !name.is_empty()).then_some(name)
    }
    let friendly = if cfg!(target_os = "macos") {
        run("/usr/sbin/scutil", &["--get", "ComputerName"])
    } else {
        None
    };
    let fallback = if cfg!(windows) {
        "DuoDeck PC"
    } else {
        "DuoDeck Mac"
    };
    friendly
        .or_else(|| run("hostname", &[]))
        .unwrap_or_else(|| fallback.to_owned())
}

/// Where identity, paired phones, settings and plugins live unless `--data-dir` says otherwise.
fn default_data_dir() -> Result<PathBuf> {
    if cfg!(windows) {
        // Local, not roaming: the certificate and device tokens belong to this computer.
        let local = env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is required")?;
        Ok(PathBuf::from(local).join("DuoDeck"))
    } else {
        let home = env::var_os("HOME").context("HOME is required")?;
        Ok(PathBuf::from(home).join("Library/Application Support/DuoDeck"))
    }
}

/// Ctrl-C or SIGTERM (what launchd sends when the login item stops).
async fn shutdown_signal() {
    tokio::select! {
        _ = os_signal() => {}
        _ = desktop::QUIT.notified() => {}
    }
}
async fn os_signal() {
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
        if let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) =
            (ctrl_close(), ctrl_logoff(), ctrl_shutdown())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = close.recv() => {}
                _ = logoff.recv() => {}
                _ = shutdown.recv() => {}
            }
            return;
        }
    }
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Appends stdout and stderr to a private log file (used when launchd starts the engine).
#[cfg(unix)]
fn redirect_output(path: &std::path::Path) -> Result<()> {
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    unsafe extern "C" {
        fn dup2(old: i32, new: i32) -> i32;
    }
    std::fs::create_dir_all(path.parent().context("log path has no parent")?)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    for fd in [1, 2] {
        if unsafe { dup2(file.as_raw_fd(), fd) } < 0 {
            bail!("could not redirect output to {}", path.display());
        }
    }
    Ok(())
}
#[cfg(windows)]
fn redirect_output(path: &std::path::Path) -> Result<()> {
    use std::os::windows::io::IntoRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(id: u32, handle: *mut std::ffi::c_void) -> i32;
    }
    // STD_OUTPUT_HANDLE and STD_ERROR_HANDLE are -11 and -12 as unsigned numbers.
    const STD_HANDLES: [u32; 2] = [0xFFFF_FFF5, 0xFFFF_FFF4];
    std::fs::create_dir_all(path.parent().context("log path has no parent")?)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // The handle stays open for the life of the process, so it is not closed here.
    let handle = file.into_raw_handle();
    for id in STD_HANDLES {
        if unsafe { SetStdHandle(id, handle) } == 0 {
            bail!("could not redirect output to {}", path.display());
        }
    }
    Ok(())
}
#[cfg(not(any(unix, windows)))]
fn redirect_output(_: &std::path::Path) -> Result<()> {
    Ok(())
}

/// The Bonjour TXT record. `fp` is the certificate's SHA-256, so a phone that found the computer by name can pin it for
/// confirmation-code pairing. It is public information (the certificate is shown to every client) and carries no secret.
fn bonjour_txt(
    computer_name: &str,
    engine_id: &str,
    fingerprint: &str,
) -> std::collections::HashMap<String, String> {
    [
        ("v", "0"),
        ("name", computer_name),
        ("id", engine_id),
        ("fp", fingerprint),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

#[cfg(test)]
mod port_tests {
    use super::bind_phones;
    use std::time::Duration;

    #[tokio::test]
    async fn a_starting_engine_waits_for_the_old_one_to_release_the_port() {
        let old = bind_phones("127.0.0.1:0", Duration::ZERO).await.unwrap();
        let address = old.local_addr().unwrap().to_string();
        let refused = bind_phones(&address, Duration::ZERO).await.unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AddrInUse);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(old);
        });
        bind_phones(&address, Duration::from_secs(5)).await.unwrap();
    }
}
#[cfg(test)]
mod bonjour_tests {
    use super::bonjour_txt;

    #[test]
    fn txt_record_carries_the_certificate_fingerprint() {
        let fp = "ab".repeat(32);
        let txt = bonjour_txt("Gio's Mac", "engine-1", &fp);
        assert_eq!(txt.get("fp"), Some(&fp));
        assert_eq!(txt.get("v").map(String::as_str), Some("0"));
        assert_eq!(txt.get("name").map(String::as_str), Some("Gio's Mac"));
        assert_eq!(txt.get("id").map(String::as_str), Some("engine-1"));
        // One TXT entry is at most 255 bytes: "fp=" plus 64 hex characters fits with room to spare.
        assert!(txt.iter().all(|(k, v)| k.len() + 1 + v.len() <= 255));
    }
}
