#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rig_core::Storage;
use rig_server::{serve_with_listener, RigEngine};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[tauri::command]
fn get_server_port(port: tauri::State<'_, u16>) -> u16 {
    *port
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let storage = Storage::new(Storage::default_root()).expect("Failed to initialize RigBuilder storage");
    let engine = RigEngine::new(storage).expect("Failed to initialize RigBuilder engine");
    let port = engine.config.lock().lan_port;

    let bind_host = if engine.config.lock().lan_enabled {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let bind_addr: SocketAddr = format!("{}:{}", bind_host, port)
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 8787)));

    // Bind TCP socket synchronously BEFORE opening the WebView so http://127.0.0.1:<port>
    // is guaranteed ready for the very first page load.
    let std_listener = TcpListener::bind(bind_addr).unwrap_or_else(|_| {
        TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("Failed to bind local RigBuilder HTTP server")
    });
    std_listener.set_nonblocking(true).ok();
    let actual_port = std_listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let listener_holder = std::sync::Mutex::new(Some(std_listener));

    let engine_for_setup = engine.clone();

    tauri::Builder::default()
        .manage(actual_port)
        .invoke_handler(tauri::generate_handler![get_server_port])
        .setup(move |app| {
            let app_handle = app.handle().clone();
            // Wire macOS AppKit main-thread dispatcher for native AU plugin GUI windows.
            engine_for_setup.set_main_thread_runner(Arc::new(move |task| {
                if let Err(e) = app_handle.run_on_main_thread(task) {
                    error!("Failed to dispatch plugin GUI to main thread: {}", e);
                }
            }));

            // Locate built UI dist directory for both desktop WebView and LAN remote (/ and /perform).
            // Inside a packaged macOS .app bundle, prefer the bundled resource_dir/ui; when running
            // standalone from target/debug or target/release, prefer the live workspace ui/dist so
            // `npm run build:ui` changes take effect immediately without re-bundling.
            let in_app_bundle = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(|s| s.contains(".app/Contents/MacOS/")))
                .unwrap_or(false);
            let bundled_ui = app
                .path()
                .resource_dir()
                .ok()
                .map(|d| d.join("ui"))
                .filter(|p| p.exists());
            let workspace_ui = {
                let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/dist");
                if dev.exists() { Some(dev) } else { None }
            };
            let ui_dist = if in_app_bundle {
                bundled_ui.or(workspace_ui)
            } else {
                workspace_ui.or(bundled_ui)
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
        .run(tauri::generate_context!())
        .expect("error while running RigBuilder desktop app");
}
