//! DuoDeck for Windows: a tray icon that starts the engine, a window with the pairing QR and the paired phones,
//! start at login and quit. It talks to the engine only through its loopback control endpoint, like the Mac app.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod control;
#[cfg(windows)]
mod winapi;

#[cfg(windows)]
fn main() {
    app::main();
}
#[cfg(not(windows))]
fn main() {
    eprintln!("duodeck-tray runs on Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
mod app {
    use crate::{
        control::{self, Control},
        winapi,
    };
    use serde_json::{Value, json};
    use std::{
        io::Write,
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };
    use tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::WindowBuilder,
    };
    use tray_icon::{
        Icon, TrayIconBuilder,
        menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    use wry::WebViewBuilder;

    const UI: &str = include_str!("ui.html");
    /// A pairing link is good for 120 seconds; a new one is minted with this much left.
    const REFRESH_BEFORE: Duration = Duration::from_secs(15);

    enum UserEvent {
        State(String),
        Exit,
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let option = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        let data = option("--data-dir")
            .or_else(|| std::env::var("DUODECK_DATA_DIR").ok())
            .map(PathBuf::from)
            .unwrap_or_else(default_data_dir);
        let engine = option("--engine")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("DUODECK_ENGINE").map(PathBuf::from))
            .unwrap_or_else(|| sibling("duodeck-engine.exe"));
        if args.iter().any(|a| a == "--check") {
            let out = option("--out").map(PathBuf::from);
            let (text, code) = match check(&engine, &data) {
                Ok(text) => (format!("ok {text}"), 0),
                Err(e) => (format!("failed {e}"), 1),
            };
            report(out.as_deref(), &text);
            std::process::exit(code);
        }
        if !winapi::first_instance() {
            return;
        }
        let show = args.iter().any(|a| a == "--show") || first_run(&data);
        run(engine, data, show);
    }

    /// Where `--check` says how it went: a file (the tray has no console), or standard output.
    fn report(out: Option<&Path>, text: &str) {
        match out {
            Some(path) => {
                let _ = std::fs::write(path, text);
            }
            None => println!("{text}"),
        }
    }

    fn default_data_dir() -> PathBuf {
        let local = std::env::var_os("LOCALAPPDATA").unwrap_or_default();
        PathBuf::from(local).join("DuoDeck")
    }
    fn sibling(name: &str) -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
            .unwrap_or_else(|| name.into())
    }
    /// The window opens by itself once, so a new user sees the QR; afterwards it lives in the tray.
    fn first_run(data: &Path) -> bool {
        let marker = data.join("tray-seen");
        let first = !marker.exists();
        if first {
            let _ = std::fs::create_dir_all(data);
            let _ = std::fs::write(marker, "");
        }
        first
    }
    fn log(data: &Path, message: &str) {
        let dir = data.join("Logs");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("tray.log"))
        {
            let _ = writeln!(file, "{message}");
        }
    }

    fn spawn_engine(engine: &Path, data: &Path, extra: &[&str]) -> std::io::Result<Child> {
        Command::new(engine)
            .arg("--log")
            .arg("--data-dir")
            .arg(data)
            .args(extra)
            .creation_flags(winapi::CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    /// `--check`: the tray's engine handling without a window. Starts the engine, waits for it, mints a pairing link,
    /// draws its QR and stops the engine through `quit`. CI runs this on a Windows runner.
    fn check(engine: &Path, data: &Path) -> Result<String, String> {
        let mut child = spawn_engine(engine, data, &["--listen", "127.0.0.1:0", "--no-mdns"])
            .map_err(|e| format!("cannot start {}: {e}", engine.display()))?;
        let began = Instant::now();
        let result = (|| {
            let control = loop {
                if let Some(c) = Control::load(data)
                    && c.pid == child.id()
                    && c.ask(&json!({"type":"status"}))
                        .is_ok_and(|s| !s["starting"].as_bool().unwrap_or(false))
                {
                    break c;
                }
                if began.elapsed() > Duration::from_secs(30) {
                    return Err("the engine did not become ready".to_owned());
                }
                thread::sleep(Duration::from_millis(50));
            };
            let pair = control.ask(&json!({"type":"pair"}))?;
            let uri = pair["uri"].as_str().ok_or("no pairing link")?;
            if !uri.starts_with("duodeck://pair?") {
                return Err(format!("unexpected pairing link {uri}"));
            }
            let svg = control::qr_svg(uri)?;
            control.ask(&json!({"type":"quit"}))?;
            Ok(format!(
                "pairing link {} chars, QR {} bytes",
                uri.len(),
                svg.len()
            ))
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        let text = result?;
        if !status.success() {
            return Err(format!("the engine exited with {status}"));
        }
        Ok(format!("{text}, engine stopped cleanly"))
    }

    /// Keeps the engine running, mints the pairing link while the window is open and sends the view to the window.
    fn poller(
        proxy: tao::event_loop::EventLoopProxy<UserEvent>,
        data: PathBuf,
        engine: PathBuf,
        visible: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    ) {
        let mut child: Option<Child> = None;
        let mut failed_at: Option<Instant> = None;
        let mut error: Option<String> = None;
        let mut pairing: Option<(String, String, Instant)> = None;
        let mut control: Option<Control> = None;
        while !stop.load(Ordering::Relaxed) {
            control = Control::load(&data).or(control);
            let status = control
                .as_ref()
                .and_then(|c| c.ask(&json!({"type":"status"})).ok());
            if status.is_some() {
                failed_at = None;
                error = None;
            } else {
                if let Some(c) = child.as_mut()
                    && let Ok(Some(exit)) = c.try_wait()
                {
                    log(&data, &format!("the engine stopped: {exit}"));
                    error =
                        Some("The DuoDeck engine stopped. Is another copy using port 7878?".into());
                    failed_at = Some(Instant::now());
                    child = None;
                    control = None;
                }
                let retry = failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10));
                if child.is_none() && retry {
                    match spawn_engine(&engine, &data, &[]) {
                        Ok(c) => child = Some(c),
                        Err(e) => {
                            log(&data, &format!("cannot start {}: {e}", engine.display()));
                            error = Some(format!("Cannot start the engine: {e}"));
                            failed_at = Some(Instant::now());
                        }
                    }
                }
            }
            let ready = status
                .as_ref()
                .is_some_and(|s| !s["starting"].as_bool().unwrap_or(false));
            if !visible.load(Ordering::Relaxed) {
                pairing = None;
            } else if ready
                && pairing.as_ref().is_none_or(|(_, _, expires)| {
                    expires.saturating_duration_since(Instant::now()) < REFRESH_BEFORE
                })
                && let Some(c) = control.as_ref()
                && let Ok(answer) = c.ask(&json!({"type":"pair"}))
                && let Some(uri) = answer["uri"].as_str()
                && let Ok(svg) = control::qr_svg(uri)
            {
                let ttl = answer["expiresIn"].as_u64().unwrap_or(120);
                pairing = Some((
                    uri.to_owned(),
                    svg,
                    Instant::now() + Duration::from_secs(ttl),
                ));
            }
            let view = control::view(
                status.as_ref(),
                pairing
                    .as_ref()
                    .map(|(uri, svg, _)| (uri.as_str(), svg.as_str())),
                error.as_deref(),
            );
            let _ = proxy.send_event(UserEvent::State(view.to_string()));
            let pause = if status.is_none() || !ready {
                Duration::from_millis(250)
            } else if visible.load(Ordering::Relaxed) {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(3)
            };
            let until = Instant::now() + pause;
            while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
        }
        // Quit: the engine stops its plugins and removes its control file; killing it would leave plugins running.
        if let Some(c) = control.as_ref() {
            let _ = c.ask(&json!({"type":"quit"}));
        }
        if let Some(mut c) = child {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && matches!(c.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(50));
            }
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
            }
        }
        let _ = proxy.send_event(UserEvent::Exit);
    }

    fn icon() -> Icon {
        // An orange disc, drawn here so the app needs no image file.
        let size = 32u32;
        let mut rgba = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
                let inside = (dx * dx + dy * dy).sqrt() <= 14.0;
                rgba.extend_from_slice(if inside {
                    &[255, 136, 0, 255]
                } else {
                    &[0, 0, 0, 0]
                });
            }
        }
        Icon::from_rgba(rgba, size, size).expect("a 32 x 32 icon")
    }

    fn run(engine: PathBuf, data: PathBuf, show: bool) -> ! {
        let fail = |what: &str, e: &dyn std::fmt::Display| -> ! {
            log(&data, &format!("{what}: {e}"));
            std::process::exit(1)
        };
        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        let window = WindowBuilder::new()
            .with_title("DuoDeck")
            .with_inner_size(LogicalSize::new(360.0, 560.0))
            .with_resizable(false)
            .with_visible(show)
            .build(&event_loop)
            .unwrap_or_else(|e| fail("window", &e));

        let ipc_data = data.clone();
        let webview = WebViewBuilder::new()
            .with_html(UI)
            .with_ipc_handler(move |request| {
                let message = request.body().clone();
                let data = ipc_data.clone();
                thread::spawn(move || {
                    let Some(control) = Control::load(&data) else {
                        return;
                    };
                    let command: Option<Value> = match message.split_once(':') {
                        Some(("revoke", id)) => Some(json!({"type":"revoke","deviceId":id})),
                        Some(("cancel", id)) => Some(json!({"type":"pair.cancel","requestId":id})),
                        _ if message == "resume" => Some(json!({"type":"pair.resume"})),
                        _ => None,
                    };
                    if let Some(command) = command
                        && let Err(e) = control.ask(&command)
                    {
                        log(&data, &format!("{message}: {e}"));
                    }
                });
            })
            .build(&window)
            .unwrap_or_else(|e| fail("webview", &e));

        let exe = std::env::current_exe().unwrap_or_default();
        let packaged = winapi::packaged();
        let open = MenuItem::new("Open DuoDeck", true, None);
        let login = CheckMenuItem::new("Start at login", true, winapi::login_enabled(), None);
        let logs = MenuItem::new("Show logs", true, None);
        let quit = MenuItem::new("Quit DuoDeck", true, None);
        let menu = Menu::new();
        let _ = menu.append(&open);
        if !packaged {
            // An installed package starts at login through its own startup task, which Windows Settings controls.
            let _ = menu.append(&login);
        }
        let _ = menu.append(&logs);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit);
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("DuoDeck")
            .with_icon(icon())
            .build()
            .unwrap_or_else(|e| fail("tray icon", &e));

        let visible = Arc::new(AtomicBool::new(show));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (proxy, data, engine) = (proxy, data.clone(), engine);
            let (visible, stop) = (visible.clone(), stop.clone());
            thread::spawn(move || poller(proxy, data, engine, visible, stop));
        }

        event_loop.run(move |event, _, control_flow| {
            let _keep_alive = &tray;
            *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(150));
            match event {
                Event::UserEvent(UserEvent::State(view)) => {
                    let _ = webview.evaluate_script(&format!("window.render({view})"));
                }
                Event::UserEvent(UserEvent::Exit) => *control_flow = ControlFlow::Exit,
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    window.set_visible(false);
                    visible.store(false, Ordering::Relaxed);
                }
                _ => {}
            }
            while let Ok(item) = MenuEvent::receiver().try_recv() {
                if item.id == *open.id() {
                    window.set_visible(true);
                    window.set_focus();
                    visible.store(true, Ordering::Relaxed);
                } else if item.id == *login.id() {
                    if !winapi::set_login(login.is_checked(), &exe) {
                        login.set_checked(winapi::login_enabled());
                    }
                } else if item.id == *logs.id() {
                    winapi::show_folder(&data.join("Logs"));
                } else if item.id == *quit.id() {
                    stop.store(true, Ordering::Relaxed);
                    // The engine gets ten seconds to stop its plugins; after that, leave regardless.
                    thread::spawn(|| {
                        thread::sleep(Duration::from_secs(15));
                        std::process::exit(0);
                    });
                }
            }
        })
    }
}
