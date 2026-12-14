#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rig_core::Storage;
use rig_server::{serve_with_listener, RigEngine};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::Manager;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[tauri::command]
fn get_server_port(port: tauri::State<'_, Arc<Mutex<u16>>>) -> u16 {
    *port.lock().unwrap()
}

#[derive(Clone, Debug)]
struct ExistingServerInfo {
    port: u16,
    rig_name: String,
    audio_device: String,
    systemd_active: bool,
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn is_systemd_rigfoundry_active() -> bool {
    #[cfg(target_os = "linux")]
    {
        for svc in ["rigfoundry-server.service", "rigbuilder-server.service"] {
            if std::process::Command::new("systemctl")
                .args(["--user", "is-active", "--quiet", svc])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                return true;
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn http_local_request(port: u16, method: &str, path: &str, body: Option<&str>, timeout_ms: u64) -> Option<String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let req = match body {
        Some(b) => format!(
            "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            method, path, port, b.len(), b
        ),
        None => format!(
            "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            method, path, port
        ),
    };
    stream.write_all(req.as_bytes()).ok()?;
    let mut resp = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    while resp.len() < 512 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => resp.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    if resp.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&resp).into_owned())
}

fn probe_existing_rigfoundry(port: u16) -> Option<ExistingServerInfo> {
    let raw = http_local_request(port, "GET", "/api/state", None, 600)?;
    if !raw.starts_with("HTTP/1.1 200") && !raw.starts_with("HTTP/1.0 200") {
        return None;
    }
    let body = raw.split("\r\n\r\n").nth(1)?;
    let parsed = body
        .find('{')
        .and_then(|s| body.rfind('}').map(|e| &body[s..=e]))
        .and_then(|slice| serde_json::from_str::<serde_json::Value>(slice).ok());
    if let Some(val) = parsed {
        let rig_name = val
            .get("rig")
            .and_then(|r| r.get("name"))
            .and_then(|n| n.as_str())?
            .to_string();
        let audio_device = val
            .get("config")
            .and_then(|c| c.get("output_device"))
            .and_then(|d| d.as_str())
            .unwrap_or("Standby (no interface selected)")
            .to_string();
        return Some(ExistingServerInfo {
            port,
            rig_name,
            audio_device,
            systemd_active: is_systemd_rigfoundry_active(),
        });
    }
    if body.contains("\"rig\"") {
        return Some(ExistingServerInfo {
            port,
            rig_name: "Active Rig".to_string(),
            audio_device: "Running".to_string(),
            systemd_active: is_systemd_rigfoundry_active(),
        });
    }
    None
}

fn stop_existing_server_and_bind(port: u16, bind_addr: SocketAddr) -> TcpListener {
    // 1. Flush any unsaved draft on the existing server before stopping it.
    let _ = http_local_request(port, "POST", "/api/rigs/flush-draft", Some("{}"), 400);

    // 2. If supervised by systemd --user on Linux, stop the service cleanly so it won't auto-restart.
    #[cfg(target_os = "linux")]
    for svc in ["rigfoundry-server.service", "rigbuilder-server.service"] {
        if std::process::Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", svc])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            info!("Stopping systemd --user {} before starting embedded server", svc);
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", svc])
                .status();
        }
    }

    // 3. Also ask the running HTTP server to shut down cleanly (handles standalone `rig-server` or macOS).
    let _ = http_local_request(port, "POST", "/api/system/stop", Some("{}"), 400);

    // 4. Poll until the configured port is released (up to 5 seconds).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(listener) = TcpListener::bind(bind_addr) {
            return listener;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    warn!(
        "Port {} did not free up in time; binding new embedded server on an ephemeral local port",
        port
    );
    TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("Failed to bind fallback local RigFoundry HTTP server")
}

fn resolve_ui_dist(app: &tauri::AppHandle) -> Option<PathBuf> {
    let in_app_bundle = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.contains(".app/Contents/MacOS/")))
        .unwrap_or(false);
    let env_ui = std::env::var("RIGFOUNDRY_UI_DIR")
        .or_else(|_| std::env::var("RIGBUILDER_UI_DIR"))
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
    if in_app_bundle {
        env_ui.or(bundled_ui).or(exe_sibling_ui).or(workspace_ui)
    } else {
        env_ui.or(workspace_ui).or(exe_sibling_ui).or(bundled_ui)
    }
}

fn wire_and_start_embedded_engine(
    app_handle: &tauri::AppHandle,
    engine: Arc<RigEngine>,
    std_listener: TcpListener,
    allow_close: Arc<AtomicBool>,
) -> u16 {
    let _ = std_listener.set_nonblocking(true);
    let actual_port = std_listener.local_addr().map(|a| a.port()).unwrap_or(8787);

    // Wire macOS AppKit / Linux main-thread dispatcher for native plugin GUI windows.
    let h_gui = app_handle.clone();
    engine.set_main_thread_runner(Arc::new(move |task| {
        if let Err(e) = h_gui.run_on_main_thread(task) {
            error!("Failed to dispatch plugin GUI to main thread: {}", e);
        }
    }));

    // Wire window-close callback used after the user confirms Save/Keep Draft/Discard on quit.
    let close_app_handle = app_handle.clone();
    let allow_close_cb = allow_close.clone();
    engine.set_close_window_handler(Arc::new(move || {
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

    let ui_dist = resolve_ui_dist(app_handle);
    info!("Serving RigFoundry UI from: {:?}", ui_dist);
    engine.spawn_setlist_prewarm();

    let eng_server = engine.clone();
    tauri::async_runtime::spawn(async move {
        match tokio::net::TcpListener::from_std(std_listener) {
            Ok(tok_l) => {
                if let Err(e) = serve_with_listener(eng_server, tok_l, ui_dist).await {
                    error!("Embedded server error: {}", e);
                }
            }
            Err(e) => error!("Failed to convert TcpListener: {}", e),
        }
    });

    actual_port
}

fn render_chooser_html(info: &ExistingServerInfo) -> String {
    let rig_esc = escape_html(&info.rig_name);
    let dev_esc = escape_html(&info.audio_device);
    let svc_badge = if info.systemd_active {
        r#"<span class="pill">systemd autostart</span>"#
    } else {
        ""
    };
    let start_new_desc = if info.systemd_active {
        "Stops <code>rigfoundry-server.service</code> cleanly and launches a fresh embedded engine inside this desktop app."
    } else {
        "Stops the existing background server cleanly and launches a fresh embedded engine inside this desktop app."
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>RigFoundry — Existing Server Detected</title>
<style>
  :root {{
    color-scheme: dark;
    --bg: #0e0f11;
    --card: #16181d;
    --card-2: #1d2028;
    --line: #2a2e38;
    --text: #eef1f6;
    --muted: #98a1b3;
    --accent: #3ddc97;
    --accent-dim: rgba(61, 220, 151, 0.14);
    --warn: #f2b84b;
  }}
  * {{ box-sizing: border-box; }}
  html, body {{
    margin: 0; height: 100%; background: var(--bg); color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, sans-serif;
    display: flex; align-items: center; justify-content: center;
    -webkit-font-smoothing: antialiased;
  }}
  .card {{
    width: min(520px, calc(100vw - 32px));
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 16px;
    padding: 26px 26px 22px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.55);
  }}
  .top-badges {{ display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-bottom: 12px; }}
  .pill {{
    display: inline-flex; align-items: center; gap: 6px;
    font-size: 11px; font-weight: 700; letter-spacing: 0.04em; text-transform: uppercase;
    padding: 4px 9px; border-radius: 999px;
    background: var(--accent-dim); color: var(--accent); border: 1px solid rgba(61,220,151,0.35);
  }}
  .dot {{ width: 7px; height: 7px; border-radius: 50%; background: var(--accent); box-shadow: 0 0 8px var(--accent); }}
  h1 {{ margin: 0 0 8px; font-size: 21px; font-weight: 700; letter-spacing: -0.01em; }}
  .lead {{ margin: 0 0 18px; color: var(--muted); font-size: 13.5px; line-height: 1.5; }}
  .meta {{
    background: var(--card-2); border: 1px solid var(--line); border-radius: 10px;
    padding: 12px 14px; margin-bottom: 18px; display: grid; gap: 7px; font-size: 13px;
  }}
  .meta-row {{ display: flex; justify-content: space-between; gap: 12px; }}
  .meta-k {{ color: var(--muted); }}
  .meta-v {{ font-weight: 600; text-align: right; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }}
  .choices {{ display: grid; gap: 10px; }}
  button.choice {{
    width: 100%; text-align: left; padding: 14px 16px; border-radius: 11px; cursor: pointer;
    background: var(--card-2); border: 1px solid var(--line); color: var(--text);
    transition: border-color 120ms ease, background 120ms ease, transform 80ms ease;
  }}
  button.choice:hover:not(:disabled) {{ border-color: #464e60; background: #232732; }}
  button.choice:active:not(:disabled) {{ transform: translateY(1px); }}
  button.choice.primary {{
    background: var(--accent-dim); border-color: rgba(61, 220, 151, 0.55);
  }}
  button.choice.primary:hover:not(:disabled) {{ background: rgba(61, 220, 151, 0.22); border-color: var(--accent); }}
  button.choice:disabled {{ opacity: 0.55; cursor: wait; }}
  .c-title {{ font-size: 15px; font-weight: 700; margin-bottom: 4px; display: flex; align-items: center; justify-content: space-between; }}
  .c-tag {{ font-size: 11px; font-weight: 600; color: var(--accent); }}
  .c-desc {{ font-size: 12.5px; color: var(--muted); line-height: 1.45; }}
  code {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11.5px; color: var(--text); }}
  .foot {{ display: flex; align-items: center; justify-content: space-between; margin-top: 16px; gap: 12px; }}
  .status {{ font-size: 12.5px; color: var(--warn); min-height: 18px; }}
  .quit-btn {{
    background: transparent; border: 1px solid var(--line); color: var(--muted);
    padding: 7px 14px; border-radius: 8px; cursor: pointer; font-size: 12.5px; font-weight: 600;
  }}
  .quit-btn:hover:not(:disabled) {{ color: var(--text); border-color: #464e60; }}
</style>
</head>
<body>
  <div class="card">
    <div class="top-badges">
      <span class="pill"><span class="dot"></span> Server Running · :{port}</span>
      {svc_badge}
    </div>
    <h1>RigFoundry Server Already Running</h1>
    <p class="lead">An active <code>rig-server</code> instance is already running on this machine. Choose how you want this desktop window to launch:</p>
    <div class="meta">
      <div class="meta-row"><span class="meta-k">Server Address</span><span class="meta-v">http://127.0.0.1:{port}</span></div>
      <div class="meta-row"><span class="meta-k">Active Rig</span><span class="meta-v">{rig_esc}</span></div>
      <div class="meta-row"><span class="meta-k">Audio Output</span><span class="meta-v">{dev_esc}</span></div>
    </div>
    <div class="choices">
      <button type="button" class="choice primary" id="connectBtn" autofocus>
        <div class="c-title"><span>Connect to Existing Server</span><span class="c-tag">Recommended</span></div>
        <div class="c-desc">Attach this window directly to the running server with zero audio interruption. Closing this window leaves the background server running.</div>
      </button>
      <button type="button" class="choice" id="startNewBtn">
        <div class="c-title"><span>Start New Server</span></div>
        <div class="c-desc">{start_new_desc}</div>
      </button>
    </div>
    <div class="foot">
      <div class="status" id="statusMsg"></div>
      <button type="button" class="quit-btn" id="quitBtn">Quit</button>
    </div>
  </div>
<script>
  const btns = [document.getElementById('connectBtn'), document.getElementById('startNewBtn'), document.getElementById('quitBtn')];
  const statusEl = document.getElementById('statusMsg');
  function setBusy(msg) {{
    btns.forEach(b => b.disabled = true);
    statusEl.textContent = msg;
  }}
  async function choose(endpoint, msg) {{
    setBusy(msg);
    try {{
      const res = await fetch(endpoint, {{ method: 'POST' }});
      const data = await res.json();
      if (data.ok && data.url) {{
        window.location.href = data.url;
      }} else if (!data.ok) {{
        statusEl.textContent = data.error || 'Action failed';
        btns.forEach(b => b.disabled = false);
      }}
    }} catch (err) {{
      statusEl.textContent = String(err);
      btns.forEach(b => b.disabled = false);
    }}
  }}
  document.getElementById('connectBtn').addEventListener('click', () => choose('/choose/connect', 'Connecting to existing server…'));
  document.getElementById('startNewBtn').addEventListener('click', () => choose('/choose/start-new', 'Stopping existing server & starting new engine…'));
  document.getElementById('quitBtn').addEventListener('click', () => choose('/choose/quit', 'Closing…'));
  window.addEventListener('keydown', (e) => {{
    if (e.key === 'Escape') document.getElementById('quitBtn').click();
  }});
</script>
</body>
</html>"#,
        port = info.port,
        svc_badge = svc_badge,
        rig_esc = rig_esc,
        dev_esc = dev_esc,
        start_new_desc = start_new_desc,
    )
}

fn spawn_chooser_server(
    chooser_listener: TcpListener,
    info: ExistingServerInfo,
    bind_addr: SocketAddr,
    app_handle: tauri::AppHandle,
    engine_slot: Arc<Mutex<Option<Arc<RigEngine>>>>,
    port_state: Arc<Mutex<u16>>,
    allow_close: Arc<AtomicBool>,
) {
    let html = Arc::new(render_chooser_html(&info));
    std::thread::spawn(move || {
        for stream_res in chooser_listener.incoming() {
            let Ok(mut stream) = stream_res else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req_line = String::from_utf8_lossy(&req_buf[..n]);
            let first = req_line.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("/");

            match (method, path) {
                ("GET", "/") | ("GET", "/index.html") => {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        html.len(),
                        html
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                ("POST", "/choose/connect") => {
                    info!("User chose to connect desktop frontend to existing server on port {}", info.port);
                    *port_state.lock().unwrap() = info.port;
                    let h = app_handle.clone();
                    let title = format!("RigFoundry (Connected · :{})", info.port);
                    let _ = app_handle.run_on_main_thread(move || {
                        if let Some(win) = h.get_webview_window("main") {
                            let _ = win.set_title(&title);
                        }
                    });
                    let body = format!(r#"{{"ok":true,"url":"http://127.0.0.1:{}/"}}"#, info.port);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    break;
                }
                ("POST", "/choose/start-new") => {
                    info!("User chose to stop existing server on port {} and start a new embedded server", info.port);
                    let std_listener = stop_existing_server_and_bind(info.port, bind_addr);
                    let result = Storage::new(Storage::default_root())
                        .and_then(|s| RigEngine::new(s));
                    match result {
                        Ok(eng) => {
                            let new_port = wire_and_start_embedded_engine(
                                &app_handle,
                                eng.clone(),
                                std_listener,
                                allow_close.clone(),
                            );
                            *engine_slot.lock().unwrap() = Some(eng);
                            *port_state.lock().unwrap() = new_port;
                            let body = format!(r#"{{"ok":true,"url":"http://127.0.0.1:{}/"}}"#, new_port);
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            break;
                        }
                        Err(e) => {
                            error!("Failed to initialize new RigFoundry engine: {}", e);
                            let body = serde_json::json!({ "ok": false, "error": e.to_string() }).to_string();
                            let resp = format!(
                                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                    }
                }
                ("POST", "/choose/quit") => {
                    let body = r#"{"ok":true}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let h = app_handle.clone();
                    let _ = app_handle.run_on_main_thread(move || {
                        h.exit(0);
                    });
                    break;
                }
                _ => {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        }
    });
}

enum StartupMode {
    Embedded {
        listener: TcpListener,
        engine: Arc<RigEngine>,
        port: u16,
    },
    ChooseExisting {
        info: ExistingServerInfo,
        bind_addr: SocketAddr,
    },
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let storage = Storage::new(Storage::default_root()).expect("Failed to initialize RigFoundry storage");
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

    // Bind TCP socket BEFORE initializing RigEngine / audio so we never accidentally
    // open a second overlapping audio stream on top of an already-running rig-server!
    let startup_mode = match TcpListener::bind(bind_addr) {
        Ok(listener) => {
            let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
            let engine = RigEngine::new(storage).expect("Failed to initialize RigFoundry engine");
            StartupMode::Embedded {
                listener,
                engine,
                port: actual_port,
            }
        }
        Err(_) => {
            if let Some(info) = probe_existing_rigfoundry(port) {
                info!(
                    "Detected existing RigFoundry server on port {} (rig='{}') — presenting Connect / Start New dialog",
                    port, info.rig_name
                );
                StartupMode::ChooseExisting { info, bind_addr }
            } else {
                let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                    .expect("Failed to bind local RigFoundry HTTP server");
                let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                let engine = RigEngine::new(storage).expect("Failed to initialize RigFoundry engine");
                StartupMode::Embedded {
                    listener,
                    engine,
                    port: actual_port,
                }
            }
        }
    };

    let initial_port = match &startup_mode {
        StartupMode::Embedded { port, .. } => *port,
        StartupMode::ChooseExisting { info, .. } => info.port,
    };
    let initial_engine = match &startup_mode {
        StartupMode::Embedded { engine, .. } => Some(engine.clone()),
        StartupMode::ChooseExisting { .. } => None,
    };

    let port_state = Arc::new(Mutex::new(initial_port));
    let engine_slot: Arc<Mutex<Option<Arc<RigEngine>>>> = Arc::new(Mutex::new(initial_engine));
    let startup_holder = Mutex::new(Some(startup_mode));

    let allow_close = Arc::new(AtomicBool::new(false));
    let allow_close_for_setup = allow_close.clone();
    let allow_close_for_event = allow_close.clone();
    let engine_for_close = engine_slot.clone();
    let engine_for_exit = engine_slot.clone();
    let engine_for_setup = engine_slot.clone();
    let port_for_setup = port_state.clone();
    let last_close_prompt = Arc::new(Mutex::new(None::<Instant>));

    tauri::Builder::default()
        .manage(port_state)
        .invoke_handler(tauri::generate_handler![get_server_port])
        .on_window_event(move |window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let Some(eng) = engine_for_close.lock().unwrap().clone() else {
                    // Frontend is attached to an external rig-server (or still on chooser dialog):
                    // close only this window without interrupting the background server.
                    return;
                };
                eng.flush_pending_draft(true);
                if allow_close_for_event.load(Ordering::SeqCst) {
                    return;
                }
                if !eng.is_dirty() {
                    return;
                }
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
                        "if (window.__rigfoundryRequestClose) { window.__rigfoundryRequestClose(); } else { fetch('/api/app/confirm-close', { method: 'POST' }); }",
                    );
                }
            }
        })
        .setup(move |app| {
            let mode = startup_holder.lock().unwrap().take();
            match mode {
                Some(StartupMode::Embedded {
                    listener,
                    engine,
                    port: _,
                }) => {
                    let actual_port = wire_and_start_embedded_engine(
                        app.handle(),
                        engine,
                        listener,
                        allow_close_for_setup.clone(),
                    );
                    *port_for_setup.lock().unwrap() = actual_port;

                    let vite_running = TcpStream::connect_timeout(
                        &SocketAddr::from(([127, 0, 0, 1], 5173)),
                        Duration::from_millis(80),
                    )
                    .is_ok();

                    if !vite_running {
                        if let Some(win) = app.get_webview_window("main") {
                            let target = format!("http://127.0.0.1:{}/", actual_port);
                            info!("Loading RigFoundry UI in desktop window from {}", target);
                            if let Ok(url) = target.parse() {
                                let _ = win.navigate(url);
                            }
                        }
                    }
                }
                Some(StartupMode::ChooseExisting { info, bind_addr }) => {
                    let chooser_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                        .expect("Failed to bind RigFoundry startup chooser");
                    let chooser_port = chooser_listener
                        .local_addr()
                        .map(|a| a.port())
                        .unwrap_or(0);

                    spawn_chooser_server(
                        chooser_listener,
                        info,
                        bind_addr,
                        app.handle().clone(),
                        engine_for_setup.clone(),
                        port_for_setup.clone(),
                        allow_close_for_setup.clone(),
                    );

                    if let Some(win) = app.get_webview_window("main") {
                        let target = format!("http://127.0.0.1:{}/", chooser_port);
                        info!("Showing existing-server chooser dialog at {}", target);
                        if let Ok(url) = target.parse() {
                            let _ = win.navigate(url);
                        }
                    }
                }
                None => {}
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building RigFoundry desktop app")
        .run(move |_app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(eng) = engine_for_exit.lock().unwrap().clone() {
                    eng.flush_pending_draft(true);
                }
            }
        });
}
