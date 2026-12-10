#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rig_core::Storage;
use rig_server::{serve_with_listener, RigEngine};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Manager;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[tauri::command]
fn get_server_port(port: tauri::State<'_, u16>) -> u16 {
    *port
}

fn is_existing_rigbuilder_running(port: u16) -> bool {
    use std::io::{Read, Write};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let req = format!(
        "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        port
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            let head = String::from_utf8_lossy(&buf[..n]);
            head.starts_with("HTTP/1.1 200") && head.contains("\"rig\"")
        }
        _ => false,
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let storage = Storage::new(Storage::default_root()).expect("Failed to initialize RigBuilder storage");
    let boot_cfg = storage.load_config();
    let port = boot_cfg.lan_port;
    let bind_host = if boot_cfg.lan_enabled {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let bind_addr: SocketAddr = format!("{}:{}", bind_host, port)
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 8787)));

    // Bind TCP socket BEFORE initializing RigEngine / CoreAudio so we never accidentally
    // open a second overlapping CoreAudio stream on top of an already-running RigBuilder!
    let std_listener = match TcpListener::bind(bind_addr) {
        Ok(l) => l,
        Err(_) => {
            if is_existing_rigbuilder_running(port) {
                error!(
                    "RigBuilder is already running on port {} — exiting duplicate instance to prevent overlapping audio streams",
                    port
                );
                return;
            }
            TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .expect("Failed to bind local RigBuilder HTTP server")
        }
    };
    std_listener.set_nonblocking(true).ok();
    let actual_port = std_listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let listener_holder = std::sync::Mutex::new(Some(std_listener));

    let engine = RigEngine::new(storage).expect("Failed to initialize RigBuilder engine");

    let engine_for_setup = engine.clone();
    let engine_for_close = engine.clone();
    let engine_for_exit = engine.clone();
    let allow_close = Arc::new(AtomicBool::new(false));
    let allow_close_for_setup = allow_close.clone();
    let allow_close_for_event = allow_close.clone();
    let last_close_prompt = Arc::new(std::sync::Mutex::new(None::<Instant>));

    tauri::Builder::default()
        .manage(actual_port)
        .invoke_handler(tauri::generate_handler![get_server_port])
        .on_window_event(move |window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                engine_for_close.flush_pending_draft(true);
                if allow_close_for_event.load(Ordering::SeqCst) {
                    return;
                }
                if !engine_for_close.is_dirty() {
                    return;
                }
                // Only prompt inside the Editor view (not Performance Mode), and allow a second
                // close click within 4 seconds to force-close in case the webview is unresponsive.
                let on_perform = window
                    .get_webview_window(window.label())
                    .and_then(|wv| wv.url().ok())
                    .map(|u| u.path().starts_with("/perform"))
                    .unwrap_or(false);
                if on_perform {
                    return;
                }
                let mut last = last_close_prompt.lock().unwrap();
                if let Some(prev) = *last {
                    if prev.elapsed() < Duration::from_secs(4) {
                        return;
                    }
                }
                *last = Some(Instant::now());
                drop(last);

                api.prevent_close();
                if let Some(wv) = window.get_webview_window(window.label()) {
                    let _ = wv.eval(
                        "if (window.__rigbuilderRequestClose) { window.__rigbuilderRequestClose(); } else { fetch('/api/app/confirm-close', { method: 'POST' }); }",
                    );
                }
            }
        })
        .setup(move |app| {
            let app_handle = app.handle().clone();
            // Wire macOS AppKit main-thread dispatcher for native AU plugin GUI windows.
            engine_for_setup.set_main_thread_runner(Arc::new(move |task| {
                if let Err(e) = app_handle.run_on_main_thread(task) {
                    error!("Failed to dispatch plugin GUI to main thread: {}", e);
                }
            }));

            // Wire window-close callback used after the user confirms Save/Keep Draft/Discard on quit.
            let close_app_handle = app.handle().clone();
            let allow_close_cb = allow_close_for_setup.clone();
            engine_for_setup.set_close_window_handler(Arc::new(move || {
                allow_close_cb.store(true, Ordering::SeqCst);
                let h = close_app_handle.clone();
                let _ = close_app_handle.run_on_main_thread(move || {
                    if let Some(win) = h.get_webview_window("main") {
                        let _ = win.close();
                    } else {
                        h.exit(0);
                    }
                });
            }));

            // Locate built UI dist directory for both desktop WebView and LAN remote (/ and /perform).
            // Inside a packaged macOS .app bundle, prefer the bundled resource_dir/ui; when running
            // standalone from target/debug or target/release, prefer the live workspace ui/dist so
            // `npm run build:ui` changes take effect immediately without re-bundling.
            let in_app_bundle = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(|s| s.contains(".app/Contents/MacOS/")))
                .unwrap_or(false);
            let env_ui = std::env::var("RIGBUILDER_UI_DIR")
                .ok()
                .map(PathBuf::from)
                .filter(|p| p.exists());
            let bundled_ui = app
                .path()
                .resource_dir()
                .ok()
                .map(|d| d.join("ui"))
                .filter(|p| p.exists());
            let exe_sibling_ui = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .and_then(|dir| {
                    let dist = dir.join("ui/dist");
                    if dist.exists() {
                        Some(dist)
                    } else {
                        let flat = dir.join("ui");
                        if flat.exists() { Some(flat) } else { None }
                    }
                });
            let workspace_ui = {
                let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/dist");
                if dev.exists() { Some(dev) } else { None }
            };
            let ui_dist = if in_app_bundle {
                env_ui.or(bundled_ui).or(exe_sibling_ui).or(workspace_ui)
            } else {
                env_ui.or(workspace_ui).or(exe_sibling_ui).or(bundled_ui)
            };
            info!("Serving RigBuilder UI from: {:?}", ui_dist);

            let eng_server = engine_for_setup.clone();
            // Quietly pre-warm upcoming setlist plugins in the background so rig switching is near-instant.
            engine_for_setup.spawn_setlist_prewarm();
            if let Some(std_l) = listener_holder.lock().unwrap().take() {
                tauri::async_runtime::spawn(async move {
                    match tokio::net::TcpListener::from_std(std_l) {
                        Ok(tok_l) => {
                            if let Err(e) = serve_with_listener(eng_server, tok_l, ui_dist).await {
                                error!("Embedded server error: {}", e);
                            }
                        }
                        Err(e) => error!("Failed to convert TcpListener: {}", e),
                    }
                });
            }

            // If Vite dev server isn't running on :5173, navigate the main window directly
            // to our embedded Rust server so `./target/debug/rigbuilder-app` works standalone!
            let vite_running = TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], 5173)),
                Duration::from_millis(80),
            )
            .is_ok();

            if !vite_running {
                if let Some(win) = app.get_webview_window("main") {
                    let target = format!("http://127.0.0.1:{}/", actual_port);
                    info!("Loading RigBuilder UI in desktop window from {}", target);
                    if let Ok(url) = target.parse() {
                        let _ = win.navigate(url);
                    }
                }
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building RigBuilder desktop app")
        .run(move |_app, event| {
            if let tauri::RunEvent::Exit = event {
                engine_for_exit.flush_pending_draft(true);
            }
        });
}
