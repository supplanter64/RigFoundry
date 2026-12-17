use crate::engine::{RigEngine, ServerEvent};
use crate::sync::{send_discovery_probe, spawn_lan_discovery, SyncExportOpts, SyncImportRequest, SyncManifest};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use rig_audio::{AudioStreamConfig, TestGuitarStyle};
use rig_core::{
    ExpressionPedalAssignment, FootswitchAssignment, GlobalEqConfig, InputConfig, MidiTarget,
    MidiTrigger, MixConfig, OutputConfig, Rig, RoutingTopology, Setlist, SlotStrip,
    UiProfilesConfig,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tracing::info;

struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": self.0.to_string() })),
        )
            .into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

type ApiResult<T = Value> = Result<Json<T>, ApiError>;

pub fn build_router(engine: Arc<RigEngine>, ui_dist_dir: Option<PathBuf>) -> Router {
    let api = Router::new()
        .route("/api/state", get(get_state))
        .route("/api/plugins", get(get_plugins))
        .route("/api/plugins/rescan", post(rescan_plugins))
        .route("/api/plugins/favorite", post(toggle_plugin_favorite))
        .route("/api/ir-files", get(get_ir_files))
        .route("/api/files/library/add", post(add_library_dir))
        .route("/api/files/library/remove", post(remove_library_dir))
        .route("/api/files/import-folder", post(import_capture_folder))
        .route(
            "/api/files/upload",
            post(upload_capture_file).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/api/files/consolidate", post(consolidate_capture_library))
        .route("/api/files/delete", post(delete_capture_file))
        .route("/api/files/favorite", post(toggle_capture_favorite))
        .route("/api/files/pick-folder", post(pick_folder))
        .route("/api/rigs/load", post(load_rig))
        .route("/api/rigs/save", post(save_rig))
        .route("/api/rigs/save-as", post(save_rig_as))
        .route("/api/rigs/discard-draft", post(discard_draft))
        .route("/api/rigs/flush-draft", post(flush_draft))
        .route("/api/rigs/new", post(new_rig))
        .route("/api/rigs/rename", post(rename_rig))
        .route("/api/rigs/delete", post(delete_rig))
        .route("/api/rigs/step", post(step_rig))
        .route("/api/rigs/import", post(import_rig))
        .route("/api/app/confirm-close", post(confirm_app_close))
        .route("/api/rigs/color", post(set_rig_color))
        .route("/api/rigs/spillover", post(set_rig_spillover))
        .route("/api/rigs/default-di", post(set_rig_default_di))
        .route("/api/rigs/tempo", post(set_tempo))
        .route("/api/setlists/save", post(save_setlist))
        .route("/api/setlists/delete", post(delete_setlist))
        .route("/api/setlists/select", post(select_setlist))
        .route("/api/chain/routing", post(set_routing))
        .route("/api/chain/slot/load", post(load_slot_plugin))
        .route("/api/chain/slot/remove", post(remove_slot))
        .route("/api/chain/slot/move", post(move_slot))
        .route("/api/chain/slot/lane", post(set_slot_lane))
        .route("/api/chain/slot/add", post(add_slot))
        .route("/api/chain/slot/duplicate", post(duplicate_slot))
        .route("/api/chain/slot/copy", post(copy_slot))
        .route("/api/chain/slot/paste", post(paste_slot))
        .route("/api/block-presets", get(list_block_presets))
        .route("/api/block-presets/save", post(save_block_preset))
        .route("/api/block-presets/apply", post(apply_block_preset))
        .route("/api/block-presets/rename", post(rename_block_preset))
        .route("/api/block-presets/delete", post(delete_block_preset))
        .route("/api/chain/slot/delete", post(delete_slot))
        .route("/api/chain/compact", post(compact_slots))
        .route("/api/chain/slot/bypass", post(set_slot_bypass))
        .route("/api/chain/slot/param", post(set_slot_param))
        .route("/api/chain/slot/strip", post(set_slot_strip))
        .route("/api/chain/slot/pin", post(set_slot_pinned))
        .route("/api/chain/slot/rename", post(rename_slot))
        .route("/api/chain/slot/param-label", post(set_slot_param_label))
        .route("/api/chain/slot/param-labels", post(set_slot_param_labels_bulk))
        .route("/api/chain/slot/preset", post(load_slot_preset))
        .route("/api/chain/slot/file", post(set_slot_file))
        .route("/api/chain/slot/gui", post(open_slot_gui))
        .route("/api/io/input", post(set_input))
        .route("/api/io/mix", post(set_mix))
        .route("/api/io/output", post(set_output))
        .route("/api/io/global-eq", post(set_global_eq))
        .route("/api/io/global-eq/presets/save", post(save_global_eq_preset))
        .route("/api/io/global-eq/presets/delete", post(delete_global_eq_preset))
        .route("/api/footswitches/save", post(set_footswitches))
        .route("/api/footswitches/trigger", post(trigger_footswitch))
        .route("/api/expression/move", post(move_expression_pedal))
        .route("/api/history/undo", post(undo))
        .route("/api/history/redo", post(redo))
        .route("/api/history/jump", post(jump_history))
        .route("/api/history/compare", post(toggle_compare))
        .route("/api/audio/devices", get(get_audio_devices))
        .route("/api/audio/config", post(set_audio_config))
        .route("/api/audio/restart", post(restart_audio))
        .route("/api/audio/stop", post(stop_audio))
        .route("/api/system/restart", post(restart_system))
        .route("/api/system/stop", post(stop_system))
        .route("/api/audio/tuner", post(set_tuner))
        .route("/api/audio/spectrum", post(set_spectrum))
        .route("/api/audio/cpu-profiler", post(set_cpu_profiler))
        .route("/api/audio/xruns/reset", post(reset_xruns))
        .route("/api/audio/test-tone", post(set_test_tone))
        .route("/api/audio/di-files", get(get_di_files))
        .route("/api/audio/di-files/rename", post(rename_di_file))
        .route("/api/audio/di-files/delete", post(delete_di_file))
        .route("/api/audio/di-record/start", post(start_di_record))
        .route("/api/audio/di-record/stop", post(stop_di_record))
        .route(
            "/api/audio/test-wav-upload",
            post(upload_test_wav).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/api/midi/connect", post(connect_midi))
        .route("/api/midi/pc-config", post(set_midi_pc_config))
        .route("/api/midi/binding/add", post(add_midi_binding))
        .route("/api/midi/learn/start", post(start_midi_learn))
        .route("/api/midi/learn/cancel", post(cancel_midi_learn))
        .route("/api/midi/binding/delete", post(delete_midi_binding))
        .route("/api/config/theme", post(set_theme))
        .route("/api/config/meters", post(set_meters_enabled))
        .route("/api/config/ui", post(set_ui_config))
        .route("/api/config/sync-peer", post(set_sync_peer_url))
        .route("/api/sync/peers", get(get_sync_peers))
        .route(
            "/api/sync/substitutions",
            get(get_sync_substitutions).post(set_sync_substitutions),
        )
        .route("/api/sync/manifest", get(get_sync_manifest))
        .route("/api/sync/preview", post(preview_sync_manifest))
        .route("/api/sync/export", post(export_sync_bundle))
        .route(
            "/api/sync/import",
            post(import_sync_bundle).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route(
            "/api/sync/resource",
            get(download_sync_resource)
                .post(upload_sync_resource)
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/ws", get(ws_handler))
        .with_state(engine);

    let mut router = api.layer(CorsLayer::permissive());

    if let Some(dir) = ui_dist_dir {
        if dir.exists() {
            let perform_html = dir.join("perform.html");
            let index_html = dir.join("index.html");
            router = router
                .route_service("/perform", ServeFile::new(perform_html))
                .fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index_html)));
        }
    }

    router
}

pub async fn serve(engine: Arc<RigEngine>, bind: SocketAddr, ui_dist_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    serve_with_listener(engine, listener, ui_dist_dir).await
}

pub async fn serve_with_listener(
    engine: Arc<RigEngine>,
    listener: tokio::net::TcpListener,
    ui_dist_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    // Spawn lightweight background poller for bidirectional AU/VST3 native window parameter sync.
    let poll_eng = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(180));
        loop {
            tick.tick().await;
            poll_eng.poll_external_plugin_params_for_open_guis();
        }
    });

    // Drain lock-free dry DI recording ring buffer & check expression auto-engage timers every 50 ms.
    let rec_eng = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        loop {
            tick.tick().await;
            rec_eng.drain_di_recording();
            rec_eng.poll_expression_auto_engage();
        }
    });

    // Watchdog: automatically recover if the OS audio backend faults (e.g. Linux PipeWire/ALSA POLLERR).
    let watch_eng = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let eng_blocking = watch_eng.clone();
            let _ = tokio::task::spawn_blocking(move || {
                eng_blocking.flush_pending_draft(false);
                eng_blocking.check_and_recover_faulted_audio();
            })
            .await;
        }
    });

    let addr = listener.local_addr()?;
    spawn_lan_discovery(engine.clone(), addr.port());
    let router = build_router(engine, ui_dist_dir);
    info!("RigFoundry HTTP/WS server listening on http://{}", addr);
    axum::serve(listener, router).await?;
    Ok(())
}

// ---- Handlers ----

async fn get_state(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    Ok(Json(serde_json::to_value(eng.full_state())?))
}

async fn get_plugins(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    Ok(Json(serde_json::to_value(eng.catalog())?))
}

async fn rescan_plugins(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let eng_clone = eng.clone();
    let list = tokio::task::spawn_blocking(move || eng_clone.rescan_plugins()).await??;
    Ok(Json(serde_json::to_value(list)?))
}

#[derive(Deserialize)]
struct UidReq { uid: String }

async fn toggle_plugin_favorite(State(eng): State<Arc<RigEngine>>, Json(req): Json<UidReq>) -> ApiResult {
    let favorite = eng.toggle_plugin_favorite(req.uid)?;
    Ok(Json(json!({ "ok": true, "favorite": favorite })))
}

#[derive(Deserialize, Default)]
struct IrFilesQuery {
    #[serde(default)]
    kind: Option<String>,
}

async fn get_ir_files(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<IrFilesQuery>,
) -> ApiResult {
    let eng_clone = eng.clone();
    let kind = q.kind;
    let payload = tokio::task::spawn_blocking(move || {
        eng_clone.list_capture_library(kind.as_deref())
    })
    .await?;
    Ok(Json(payload))
}

#[derive(Deserialize)]
struct LibraryDirReq {
    kind: String,
    path: String,
}

async fn add_library_dir(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<LibraryDirReq>,
) -> ApiResult {
    let stored = eng.add_capture_library_dir(&req.kind, req.path)?;
    Ok(Json(json!({ "ok": true, "path": stored })))
}

async fn remove_library_dir(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<LibraryDirReq>,
) -> ApiResult {
    eng.remove_capture_library_dir(&req.kind, &req.path)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ImportFolderReq {
    kind: String,
    source_path: String,
    #[serde(default)]
    subfolder: Option<String>,
}

async fn import_capture_folder(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<ImportFolderReq>,
) -> ApiResult {
    let payload = tokio::task::spawn_blocking(move || {
        eng.import_capture_folder(&req.kind, req.source_path, req.subfolder)
    })
    .await??;
    Ok(Json(payload))
}

#[derive(Deserialize)]
struct UploadCaptureQuery {
    kind: String,
    name: String,
    #[serde(default)]
    subfolder: Option<String>,
}

async fn upload_capture_file(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<UploadCaptureQuery>,
    body: Bytes,
) -> ApiResult {
    let payload = tokio::task::spawn_blocking(move || {
        eng.upload_capture_file(&q.kind, q.name, q.subfolder, &body)
    })
    .await??;
    Ok(Json(payload))
}

#[derive(Deserialize, Default)]
struct ConsolidateReq {
    #[serde(default)]
    import_legacy_dirs: bool,
}

async fn consolidate_capture_library(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<ConsolidateReq>,
) -> ApiResult {
    let payload = tokio::task::spawn_blocking(move || {
        eng.consolidate_capture_library(req.import_legacy_dirs)
    })
    .await??;
    Ok(Json(payload))
}

#[derive(Deserialize)]
struct DeleteCaptureReq {
    path: String,
}

async fn delete_capture_file(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<DeleteCaptureReq>,
) -> ApiResult {
    let name = eng.delete_capture_file(req.path)?;
    Ok(Json(json!({ "ok": true, "name": name })))
}

#[derive(Deserialize)]
struct CaptureFavReq {
    path: String,
}

async fn toggle_capture_favorite(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<CaptureFavReq>,
) -> ApiResult {
    let favorite = eng.toggle_capture_favorite(req.path)?;
    Ok(Json(json!({ "ok": true, "favorite": favorite })))
}

#[derive(Deserialize, Default)]
struct PickFolderReq {
    #[serde(default)]
    prompt: Option<String>,
}

async fn pick_folder(Json(req): Json<PickFolderReq>) -> ApiResult {
    #[cfg(target_os = "macos")]
    {
        let prompt = req
            .prompt
            .unwrap_or_else(|| "Select Capture / IR Library Folder".into())
            .replace('"', "")
            .replace('\\', "");
        let res = tokio::task::spawn_blocking(move || {
            let script = format!(
                "POSIX path of (choose folder with prompt \"{}\")",
                prompt
            );
            std::process::Command::new("osascript")
                .arg("-e")
                .arg(&script)
                .output()
        })
        .await?;
        match res {
            Ok(out) if out.status.success() => {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let cleaned = if raw.len() > 1 {
                    raw.trim_end_matches('/').to_string()
                } else {
                    raw
                };
                if cleaned.is_empty() {
                    Ok(Json(json!({ "ok": false, "cancelled": true })))
                } else {
                    Ok(Json(json!({ "ok": true, "path": cleaned })))
                }
            }
            _ => Ok(Json(json!({ "ok": false, "cancelled": true }))),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let prompt = req
            .prompt
            .unwrap_or_else(|| "Select Capture / IR Library Folder".into());
        let start_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .to_string_lossy()
            .to_string();
        let res = tokio::task::spawn_blocking(move || {
            // Prefer KDE Plasma's native kdialog, falling back to zenity (GTK/GNOME).
            let kd = std::process::Command::new("kdialog")
                .arg("--title")
                .arg(&prompt)
                .arg("--getexistingdirectory")
                .arg(&start_dir)
                .output();
            match kd {
                Ok(out) => Ok(out),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::process::Command::new("zenity")
                        .arg("--file-selection")
                        .arg("--directory")
                        .arg(format!("--title={}", prompt))
                        .arg(format!("--filename={}/", start_dir.trim_end_matches('/')))
                        .output()
                }
                Err(e) => Err(e),
            }
        })
        .await?;
        match res {
            Ok(out) if out.status.success() => {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let cleaned = if raw.len() > 1 {
                    raw.trim_end_matches('/').to_string()
                } else {
                    raw
                };
                if cleaned.is_empty() {
                    Ok(Json(json!({ "ok": false, "cancelled": true })))
                } else {
                    Ok(Json(json!({ "ok": true, "path": cleaned })))
                }
            }
            Ok(_) => Ok(Json(json!({ "ok": false, "cancelled": true }))),
            Err(_) => Ok(Json(json!({ "ok": false, "unsupported": true }))),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = req;
        Ok(Json(json!({ "ok": false, "unsupported": true })))
    }
}

#[derive(Deserialize)]
struct IdReq { id: String }

#[derive(Deserialize)]
struct LoadRigReq {
    id: String,
    #[serde(default)]
    discard_current_draft: bool,
}

async fn load_rig(State(eng): State<Arc<RigEngine>>, Json(req): Json<LoadRigReq>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || {
        eng_clone.load_rig_with_options(&req.id, req.discard_current_draft)
    })
    .await??;
    eng.spawn_setlist_prewarm();
    Ok(Json(json!({ "ok": true })))
}

async fn save_rig(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    eng.save_current_rig()?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct DiscardDraftReq {
    #[serde(default)]
    id: Option<String>,
    #[serde(default = "default_true")]
    revert: bool,
}

fn default_true() -> bool {
    true
}

async fn discard_draft(
    State(eng): State<Arc<RigEngine>>,
    body: Option<Json<DiscardDraftReq>>,
) -> ApiResult {
    let req = body.map(|b| b.0).unwrap_or_default();
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(id) = req.id {
            if req.revert && eng_clone.full_state().rig.id == id {
                eng_clone.discard_active_draft()
            } else {
                eng_clone.clear_draft_for_rig(&id)
            }
        } else if req.revert {
            eng_clone.discard_active_draft()
        } else {
            let active_id = eng_clone.full_state().rig.id;
            eng_clone.clear_draft_for_rig(&active_id)
        }
    })
    .await??;
    Ok(Json(json!({ "ok": true })))
}

async fn flush_draft(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || eng_clone.flush_pending_draft(true)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn confirm_app_close(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let closed = eng.trigger_close_window();
    Ok(Json(json!({ "ok": true, "closed": closed })))
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
    #[serde(default)]
    discard_current_draft: bool,
}

async fn save_rig_as(State(eng): State<Arc<RigEngine>>, Json(req): Json<NameReq>) -> ApiResult {
    let rig = eng.save_rig_as(req.name)?;
    Ok(Json(serde_json::to_value(rig)?))
}

async fn new_rig(State(eng): State<Arc<RigEngine>>, Json(req): Json<NameReq>) -> ApiResult {
    let eng_clone = eng.clone();
    let rig = tokio::task::spawn_blocking(move || {
        eng_clone.create_new_rig_with_options(req.name, req.discard_current_draft)
    })
    .await??;
    Ok(Json(serde_json::to_value(rig)?))
}

#[derive(Deserialize)]
struct RenameReq {
    id: String,
    name: String,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    clear_spillover: Option<bool>,
}

async fn rename_rig(State(eng): State<Arc<RigEngine>>, Json(req): Json<RenameReq>) -> ApiResult {
    eng.rename_rig(&req.id, req.name, req.color, req.clear_spillover)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_rig(State(eng): State<Arc<RigEngine>>, Json(req): Json<IdReq>) -> ApiResult {
    eng.delete_rig(&req.id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct StepReq {
    delta: isize,
    #[serde(default)]
    discard_current_draft: bool,
}

async fn step_rig(State(eng): State<Arc<RigEngine>>, Json(req): Json<StepReq>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || {
        eng_clone.step_rig_with_options(req.delta, req.discard_current_draft)
    })
    .await??;
    eng.spawn_setlist_prewarm();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct ImportRigQuery {
    #[serde(default)]
    discard_current_draft: bool,
}

async fn import_rig(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<ImportRigQuery>,
    Json(rig): Json<Rig>,
) -> ApiResult {
    let eng_clone = eng.clone();
    let saved = tokio::task::spawn_blocking(move || {
        eng_clone.import_rig_with_options(rig, q.discard_current_draft)
    })
    .await??;
    Ok(Json(serde_json::to_value(saved)?))
}

#[derive(Deserialize)]
struct ColorReq { color: String }

async fn set_rig_color(State(eng): State<Arc<RigEngine>>, Json(req): Json<ColorReq>) -> ApiResult {
    eng.set_rig_color(req.color);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SpilloverReq { clear_spillover: bool }

async fn set_rig_spillover(State(eng): State<Arc<RigEngine>>, Json(req): Json<SpilloverReq>) -> ApiResult {
    eng.set_rig_clear_spillover(req.clear_spillover);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DefaultDiReq {
    #[serde(default)]
    default_di_wav: Option<String>,
}

async fn set_rig_default_di(State(eng): State<Arc<RigEngine>>, Json(req): Json<DefaultDiReq>) -> ApiResult {
    let stored = eng.set_rig_default_di(req.default_di_wav)?;
    Ok(Json(json!({ "ok": true, "default_di_wav": stored })))
}

#[derive(Deserialize)]
struct TempoReq { bpm: f32 }

async fn set_tempo(State(eng): State<Arc<RigEngine>>, Json(req): Json<TempoReq>) -> ApiResult {
    eng.set_tempo(req.bpm);
    Ok(Json(json!({ "ok": true })))
}

async fn save_setlist(State(eng): State<Arc<RigEngine>>, Json(sl): Json<Setlist>) -> ApiResult {
    let saved = eng.save_setlist(sl)?;
    eng.spawn_setlist_prewarm();
    Ok(Json(serde_json::to_value(saved)?))
}

async fn delete_setlist(State(eng): State<Arc<RigEngine>>, Json(req): Json<IdReq>) -> ApiResult {
    eng.delete_setlist(&req.id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct OptIdReq { id: Option<String> }

async fn select_setlist(State(eng): State<Arc<RigEngine>>, Json(req): Json<OptIdReq>) -> ApiResult {
    eng.select_setlist(req.id);
    eng.spawn_setlist_prewarm();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RoutingReq { routing: RoutingTopology }

async fn set_routing(State(eng): State<Arc<RigEngine>>, Json(req): Json<RoutingReq>) -> ApiResult {
    eng.set_routing(req.routing);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct LoadSlotReq {
    slot: usize,
    uid: String,
    #[serde(default)]
    lane: Option<u8>,
}

async fn load_slot_plugin(State(eng): State<Arc<RigEngine>>, Json(req): Json<LoadSlotReq>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || eng_clone.load_plugin_into_slot(req.slot, &req.uid, req.lane)).await??;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SlotReq { slot: usize }

async fn remove_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<SlotReq>) -> ApiResult {
    eng.remove_slot(req.slot)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MoveSlotReq {
    from: usize,
    to: usize,
    #[serde(default)]
    lane: Option<u8>,
    #[serde(default)]
    insert: bool,
}

async fn move_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<MoveSlotReq>) -> ApiResult {
    let final_slot = eng.move_slot_ex(req.from, req.to, req.lane, req.insert)?;
    Ok(Json(json!({ "ok": true, "slot": final_slot })))
}

#[derive(Deserialize)]
struct LaneReq { slot: usize, lane: u8 }

async fn set_slot_lane(State(eng): State<Arc<RigEngine>>, Json(req): Json<LaneReq>) -> ApiResult {
    eng.set_slot_lane(req.slot, req.lane)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct AddSlotReq {
    #[serde(default)]
    lane: Option<u8>,
    #[serde(default)]
    insert_at: Option<usize>,
}

async fn add_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<AddSlotReq>) -> ApiResult {
    let idx = eng.add_slot(req.lane, req.insert_at)?;
    Ok(Json(json!({ "ok": true, "slot": idx })))
}

async fn duplicate_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<SlotReq>) -> ApiResult {
    let dst = tokio::task::spawn_blocking(move || eng.duplicate_slot(req.slot)).await??;
    Ok(Json(json!({ "ok": true, "slot": dst })))
}

async fn copy_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<SlotReq>) -> ApiResult {
    let name = eng.copy_slot(req.slot)?;
    Ok(Json(json!({ "ok": true, "name": name })))
}

#[derive(Deserialize)]
struct PasteSlotReq {
    slot: usize,
    #[serde(default)]
    insert_after: bool,
}

async fn paste_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<PasteSlotReq>) -> ApiResult {
    let (dst, name, mode) =
        tokio::task::spawn_blocking(move || eng.paste_slot(req.slot, req.insert_after)).await??;
    Ok(Json(json!({ "ok": true, "slot": dst, "name": name, "mode": mode })))
}

async fn list_block_presets(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let presets = eng.list_block_presets();
    Ok(Json(json!({ "ok": true, "presets": presets })))
}

#[derive(Deserialize)]
struct SaveBlockPresetReq {
    slot: usize,
    name: String,
}

async fn save_block_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<SaveBlockPresetReq>,
) -> ApiResult {
    let preset = tokio::task::spawn_blocking(move || eng.save_block_preset(req.slot, req.name)).await??;
    Ok(Json(json!({ "ok": true, "preset": preset })))
}

#[derive(Deserialize)]
struct ApplyBlockPresetReq {
    id: String,
    slot: usize,
    #[serde(default)]
    insert_after: bool,
}

async fn apply_block_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<ApplyBlockPresetReq>,
) -> ApiResult {
    let (dst, name, mode) =
        tokio::task::spawn_blocking(move || eng.apply_block_preset(&req.id, req.slot, req.insert_after))
            .await??;
    Ok(Json(json!({ "ok": true, "slot": dst, "name": name, "mode": mode })))
}

#[derive(Deserialize)]
struct RenameBlockPresetReq {
    id: String,
    name: String,
}

async fn rename_block_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<RenameBlockPresetReq>,
) -> ApiResult {
    let preset = eng.rename_block_preset(&req.id, req.name)?;
    Ok(Json(json!({ "ok": true, "preset": preset })))
}

#[derive(Deserialize)]
struct DeleteBlockPresetReq {
    id: String,
}

async fn delete_block_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<DeleteBlockPresetReq>,
) -> ApiResult {
    eng.delete_block_preset(&req.id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<SlotReq>) -> ApiResult {
    let slot_count = eng.delete_slot(req.slot)?;
    Ok(Json(json!({ "ok": true, "slot_count": slot_count })))
}

async fn compact_slots(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let (removed, slot_count) = eng.compact_slots()?;
    Ok(Json(json!({ "ok": true, "removed": removed, "slot_count": slot_count })))
}

#[derive(Deserialize)]
struct BypassReq { slot: usize, enabled: bool }

async fn set_slot_bypass(State(eng): State<Arc<RigEngine>>, Json(req): Json<BypassReq>) -> ApiResult {
    eng.set_slot_enabled(req.slot, req.enabled)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ParamReq { slot: usize, param_index: usize, value: f32 }

async fn set_slot_param(State(eng): State<Arc<RigEngine>>, Json(req): Json<ParamReq>) -> ApiResult {
    eng.set_slot_param(req.slot, req.param_index, req.value)?;
    let display_value = eng.format_slot_param_value(req.slot, req.param_index, req.value);
    Ok(Json(json!({ "ok": true, "display_value": display_value })))
}

#[derive(Deserialize)]
struct StripReq { slot: usize, strip: SlotStrip }

async fn set_slot_strip(
    State(eng): State<Arc<RigEngine>>,
    axum::extract::Query(q): axum::extract::Query<LiveQuery>,
    Json(req): Json<StripReq>,
) -> ApiResult {
    let is_live = matches!(q.live.as_deref(), Some("1") | Some("true"));
    eng.set_slot_strip_live(req.slot, req.strip, !is_live)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PinReq { slot: usize, pinned_params: Vec<usize> }

async fn set_slot_pinned(State(eng): State<Arc<RigEngine>>, Json(req): Json<PinReq>) -> ApiResult {
    eng.set_slot_pinned(req.slot, req.pinned_params)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RenameSlotReq {
    slot: usize,
    #[serde(default)]
    custom_name: Option<String>,
    #[serde(default)]
    custom_category: Option<rig_core::PluginCategory>,
    #[serde(default)]
    custom_color: Option<String>,
    #[serde(default)]
    update_appearance: bool,
}

async fn rename_slot(State(eng): State<Arc<RigEngine>>, Json(req): Json<RenameSlotReq>) -> ApiResult {
    let display_name = if req.update_appearance || req.custom_category.is_some() || req.custom_color.is_some() {
        eng.set_slot_appearance(req.slot, req.custom_name, req.custom_category, req.custom_color)?
    } else {
        eng.set_slot_custom_name(req.slot, req.custom_name)?
    };
    Ok(Json(json!({ "ok": true, "display_name": display_name })))
}

#[derive(Deserialize)]
struct ParamLabelReq {
    slot: usize,
    param_index: usize,
    #[serde(default)]
    label: Option<String>,
}

async fn set_slot_param_label(State(eng): State<Arc<RigEngine>>, Json(req): Json<ParamLabelReq>) -> ApiResult {
    eng.set_slot_param_label(req.slot, req.param_index, req.label)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ParamLabelsBulkReq {
    slot: usize,
    #[serde(default)]
    param_labels: std::collections::HashMap<usize, String>,
    #[serde(default)]
    pinned_params: Option<Vec<usize>>,
    #[serde(default)]
    param_overrides: Option<std::collections::HashMap<usize, rig_core::ParamOverride>>,
    #[serde(default)]
    save_for_plugin: bool,
}

async fn set_slot_param_labels_bulk(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<ParamLabelsBulkReq>,
) -> ApiResult {
    eng.set_slot_param_mapping(
        req.slot,
        req.param_labels,
        req.pinned_params,
        req.param_overrides,
        req.save_for_plugin,
    )?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PresetReq { slot: usize, preset_number: i32, preset_name: Option<String> }

async fn load_slot_preset(State(eng): State<Arc<RigEngine>>, Json(req): Json<PresetReq>) -> ApiResult {
    eng.load_slot_preset(req.slot, req.preset_number, req.preset_name)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FileReq { slot: usize, path: String }

async fn set_slot_file(State(eng): State<Arc<RigEngine>>, Json(req): Json<FileReq>) -> ApiResult {
    let stored = eng.set_slot_file(req.slot, req.path)?;
    Ok(Json(json!({ "ok": true, "path": stored })))
}

async fn open_slot_gui(State(eng): State<Arc<RigEngine>>, Json(req): Json<SlotReq>) -> ApiResult {
    let eng_clone = eng.clone();
    let slot = req.slot;
    tokio::task::spawn_blocking(move || eng_clone.open_slot_gui(slot)).await??;
    Ok(Json(json!({ "ok": true })))
}

async fn set_input(State(eng): State<Arc<RigEngine>>, Json(cfg): Json<InputConfig>) -> ApiResult {
    eng.set_input(cfg);
    Ok(Json(json!({ "ok": true })))
}

async fn set_mix(State(eng): State<Arc<RigEngine>>, Json(cfg): Json<MixConfig>) -> ApiResult {
    eng.set_mix(cfg);
    Ok(Json(json!({ "ok": true })))
}

async fn set_output(State(eng): State<Arc<RigEngine>>, Json(cfg): Json<OutputConfig>) -> ApiResult {
    eng.set_output(cfg);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct LiveQuery {
    #[serde(default)]
    live: Option<String>,
}

async fn set_global_eq(
    State(eng): State<Arc<RigEngine>>,
    axum::extract::Query(q): axum::extract::Query<LiveQuery>,
    Json(cfg): Json<GlobalEqConfig>,
) -> ApiResult {
    let is_live = matches!(q.live.as_deref(), Some("1") | Some("true"));
    eng.set_global_eq_live(cfg, !is_live);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SaveEqPresetReq {
    name: String,
    eq: GlobalEqConfig,
}

async fn save_global_eq_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<SaveEqPresetReq>,
) -> ApiResult {
    let preset = eng.save_global_eq_preset(req.name, req.eq)?;
    Ok(Json(serde_json::to_value(preset)?))
}

async fn delete_global_eq_preset(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<IdReq>,
) -> ApiResult {
    eng.delete_global_eq_preset(&req.id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FootswitchesReq {
    footswitches: Vec<FootswitchAssignment>,
    #[serde(default)]
    expression_pedals: Option<Vec<ExpressionPedalAssignment>>,
}

async fn set_footswitches(State(eng): State<Arc<RigEngine>>, Json(req): Json<FootswitchesReq>) -> ApiResult {
    eng.set_footswitches_and_pedals(req.footswitches, req.expression_pedals);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct IndexReq { index: usize }

async fn trigger_footswitch(State(eng): State<Arc<RigEngine>>, Json(req): Json<IndexReq>) -> ApiResult {
    eng.trigger_footswitch(req.index);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ExpressionMoveReq {
    index: usize,
    value: f32,
    #[serde(default)]
    live: bool,
}

async fn move_expression_pedal(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<ExpressionMoveReq>,
) -> ApiResult {
    eng.apply_expression_pedal(req.index, req.value, !req.live);
    Ok(Json(json!({ "ok": true })))
}

async fn undo(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    tokio::task::spawn_blocking(move || eng.undo()).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn redo(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    tokio::task::spawn_blocking(move || eng.redo()).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn jump_history(State(eng): State<Arc<RigEngine>>, Json(req): Json<IndexReq>) -> ApiResult {
    tokio::task::spawn_blocking(move || eng.jump_history(req.index)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn toggle_compare(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    tokio::task::spawn_blocking(move || eng.toggle_compare()).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_audio_devices() -> ApiResult {
    let devs = tokio::task::spawn_blocking(rig_audio::AudioEngine::list_devices).await?;
    Ok(Json(serde_json::to_value(devs)?))
}

async fn set_audio_config(State(eng): State<Arc<RigEngine>>, Json(cfg): Json<AudioStreamConfig>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || eng_clone.reconfigure_audio(cfg)).await??;
    eng.spawn_setlist_prewarm();
    Ok(Json(json!({ "ok": true })))
}

async fn restart_audio(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let eng_clone = eng.clone();
    tokio::task::spawn_blocking(move || eng_clone.restart_audio()).await??;
    eng.spawn_setlist_prewarm();
    Ok(Json(json!({ "ok": true })))
}

async fn stop_audio(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    eng.stop_audio()?;
    Ok(Json(json!({ "ok": true })))
}

async fn restart_system(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let raw_exe = std::env::current_exe().map_err(anyhow::Error::from)?;
    let exe_str = raw_exe.to_string_lossy();
    let exe = std::path::PathBuf::from(exe_str.strip_suffix(" (deleted)").unwrap_or(&exe_str));
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    info!("Restarting RigFoundry process via UI request ({})", exe.display());
    std::thread::spawn(move || {
        // Give axum a brief moment to flush the HTTP 200 response back to the UI.
        std::thread::sleep(Duration::from_millis(180));
        let _ = eng.stop_audio();
        std::thread::sleep(Duration::from_millis(120));
        #[cfg(unix)]
        {
            // When supervised by systemd --user (rigfoundry-server.service sets RestartForceExitStatus=42),
            // exit with status 42 so systemd restarts the unit cleanly within its own cgroup.
            if std::env::var_os("INVOCATION_ID").is_some() {
                std::process::exit(42);
            }
            use std::process::{Command, Stdio};
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c")
                .arg("sleep 0.7; exec \"$@\"")
                .arg("rigfoundry-restart")
                .arg(&exe)
                .args(&args)
                .stdin(Stdio::null());
            if let Err(e) = cmd.spawn() {
                tracing::error!("Failed to spawn restarted RigFoundry process: {}", e);
                return;
            }
        }
        #[cfg(not(unix))]
        {
            use std::process::{Command, Stdio};
            let _ = Command::new(&exe).args(&args).stdin(Stdio::null()).spawn();
        }
        std::process::exit(0);
    });
    Ok(Json(json!({ "ok": true, "restarting": true })))
}

async fn stop_system(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    info!("Stopping RigFoundry process cleanly via /api/system/stop");
    eng.flush_pending_draft(true);
    std::thread::spawn(move || {
        // Allow axum to flush the HTTP 200 response before shutting down.
        std::thread::sleep(Duration::from_millis(120));
        let _ = eng.stop_audio();
        std::thread::sleep(Duration::from_millis(80));
        std::process::exit(0);
    });
    Ok(Json(json!({ "ok": true, "stopping": true })))
}

#[derive(Deserialize)]
struct ActiveReq { active: bool }

#[derive(Deserialize)]
struct TunerReq {
    active: bool,
    #[serde(default)]
    mute: Option<bool>,
}

async fn set_tuner(State(eng): State<Arc<RigEngine>>, Json(req): Json<TunerReq>) -> ApiResult {
    eng.set_tuner_state(req.active, req.mute);
    Ok(Json(json!({ "ok": true })))
}

async fn set_spectrum(State(eng): State<Arc<RigEngine>>, Json(req): Json<ActiveReq>) -> ApiResult {
    eng.set_spectrum_active(req.active);
    Ok(Json(json!({ "ok": true })))
}

async fn set_cpu_profiler(State(eng): State<Arc<RigEngine>>, Json(req): Json<ActiveReq>) -> ApiResult {
    eng.set_cpu_profiler_active(req.active);
    Ok(Json(json!({ "ok": true })))
}

async fn reset_xruns(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    eng.reset_xruns();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TestToneReq {
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    style: Option<String>,
    #[serde(default)]
    wav_path: Option<String>,
}

async fn set_test_tone(State(eng): State<Arc<RigEngine>>, Json(req): Json<TestToneReq>) -> ApiResult {
    if let Some(path) = req.wav_path {
        let auto_play = req.active.unwrap_or(true);
        eng.load_test_wav_file(&path, auto_play)?;
        return Ok(Json(json!({ "ok": true })));
    }
    let style = req.style.as_deref().and_then(TestGuitarStyle::from_str_id);
    eng.set_test_tone(req.active, style);
    Ok(Json(json!({ "ok": true })))
}

async fn get_di_files(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    Ok(Json(json!({ "files": eng.list_di_files(), "dir": eng.storage.di_dir() })))
}

#[derive(Deserialize)]
struct RenameDiReq {
    path: String,
    name: String,
}

async fn rename_di_file(State(eng): State<Arc<RigEngine>>, Json(req): Json<RenameDiReq>) -> ApiResult {
    let (name, path) = eng.rename_di_wav(&req.path, req.name)?;
    Ok(Json(json!({ "ok": true, "name": name, "path": path })))
}

#[derive(Deserialize)]
struct DeleteDiReq {
    path: String,
}

async fn delete_di_file(State(eng): State<Arc<RigEngine>>, Json(req): Json<DeleteDiReq>) -> ApiResult {
    let name = eng.delete_di_wav(&req.path)?;
    Ok(Json(json!({ "ok": true, "name": name })))
}

async fn start_di_record(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    eng.start_di_recording()?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct StopRecReq {
    #[serde(default)]
    name: Option<String>,
}

async fn stop_di_record(
    State(eng): State<Arc<RigEngine>>,
    req: Option<Json<StopRecReq>>,
) -> ApiResult {
    let name = req.and_then(|Json(r)| r.name);
    let path = eng.stop_di_recording(name)?;
    let stem = std::path::Path::new(&path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("DI Loop")
        .to_string();
    Ok(Json(json!({ "ok": true, "path": path, "name": stem })))
}

#[derive(Deserialize)]
struct WavUploadQuery {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    play: Option<bool>,
}

async fn upload_test_wav(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<WavUploadQuery>,
    body: Bytes,
) -> ApiResult {
    let filename = q.name.unwrap_or_else(|| "custom-di.wav".into());
    let auto_play = q.play.unwrap_or(true);
    let path = eng.upload_test_wav(&filename, &body, auto_play)?;
    Ok(Json(json!({ "ok": true, "path": path })))
}

#[derive(Deserialize)]
struct MidiConnectReq { port: Option<String> }

async fn connect_midi(State(eng): State<Arc<RigEngine>>, Json(req): Json<MidiConnectReq>) -> ApiResult {
    eng.connect_midi(req.port)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MidiLearnReq { target: MidiTarget }

async fn start_midi_learn(State(eng): State<Arc<RigEngine>>, Json(req): Json<MidiLearnReq>) -> ApiResult {
    eng.start_midi_learn(req.target);
    Ok(Json(json!({ "ok": true })))
}

async fn cancel_midi_learn(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    eng.cancel_midi_learn();
    Ok(Json(json!({ "ok": true })))
}

async fn delete_midi_binding(State(eng): State<Arc<RigEngine>>, Json(req): Json<IdReq>) -> ApiResult {
    eng.delete_midi_binding(&req.id);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MidiPcConfigReq {
    mode: String,
    #[serde(default)]
    channel: u8,
}

async fn set_midi_pc_config(State(eng): State<Arc<RigEngine>>, Json(req): Json<MidiPcConfigReq>) -> ApiResult {
    eng.set_midi_pc_config(req.mode, req.channel);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AddMidiBindingReq {
    trigger: MidiTrigger,
    target: MidiTarget,
}

async fn add_midi_binding(State(eng): State<Arc<RigEngine>>, Json(req): Json<AddMidiBindingReq>) -> ApiResult {
    let binding = eng.add_midi_binding(req.trigger, req.target);
    Ok(Json(json!({ "ok": true, "binding": binding })))
}

#[derive(Deserialize)]
struct ThemeReq { theme: String }

async fn set_theme(State(eng): State<Arc<RigEngine>>, Json(req): Json<ThemeReq>) -> ApiResult {
    eng.set_theme(req.theme);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MetersReq { enabled: bool }

async fn set_meters_enabled(State(eng): State<Arc<RigEngine>>, Json(req): Json<MetersReq>) -> ApiResult {
    eng.set_meters_enabled(req.enabled);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct UiConfigReq {
    #[serde(default)]
    ui_mode: Option<String>,
    #[serde(default)]
    ui_profiles: Option<UiProfilesConfig>,
}

async fn set_ui_config(State(eng): State<Arc<RigEngine>>, Json(req): Json<UiConfigReq>) -> ApiResult {
    eng.set_ui_config(req.ui_mode, req.ui_profiles)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SyncPeerReq {
    #[serde(default)]
    url: Option<String>,
}

async fn set_sync_peer_url(State(eng): State<Arc<RigEngine>>, Json(req): Json<SyncPeerReq>) -> ApiResult {
    eng.set_sync_peer_url(req.url)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_sync_peers(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    send_discovery_probe().await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    let peers = eng.list_discovered_peers();
    Ok(Json(json!({ "ok": true, "peers": peers })))
}

#[derive(Deserialize)]
struct SyncSubstitutionsReq {
    rules: Vec<rig_core::PluginSubstitutionRule>,
}

async fn get_sync_substitutions(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let rules = eng.get_sync_substitutions();
    Ok(Json(json!({ "ok": true, "rules": rules })))
}

async fn set_sync_substitutions(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<SyncSubstitutionsReq>,
) -> ApiResult {
    let rules = eng.set_sync_substitutions(req.rules)?;
    Ok(Json(json!({ "ok": true, "rules": rules })))
}

async fn get_sync_manifest(State(eng): State<Arc<RigEngine>>) -> ApiResult {
    let manifest = tokio::task::spawn_blocking(move || eng.build_sync_manifest()).await?;
    Ok(Json(serde_json::to_value(manifest)?))
}

async fn preview_sync_manifest(
    State(eng): State<Arc<RigEngine>>,
    Json(incoming): Json<SyncManifest>,
) -> ApiResult {
    let report = tokio::task::spawn_blocking(move || eng.preview_sync_manifest(&incoming)).await?;
    Ok(Json(serde_json::to_value(report)?))
}

async fn export_sync_bundle(
    State(eng): State<Arc<RigEngine>>,
    Json(opts): Json<SyncExportOpts>,
) -> ApiResult {
    let bundle = tokio::task::spawn_blocking(move || eng.export_rig_bundle(opts)).await??;
    Ok(Json(serde_json::to_value(bundle)?))
}

async fn import_sync_bundle(
    State(eng): State<Arc<RigEngine>>,
    Json(req): Json<SyncImportRequest>,
) -> ApiResult {
    let res = tokio::task::spawn_blocking(move || eng.import_rig_bundle(req)).await??;
    Ok(Json(serde_json::to_value(res)?))
}

#[derive(Deserialize)]
struct SyncResourceQuery {
    path: String,
}

async fn download_sync_resource(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<SyncResourceQuery>,
) -> Result<Response, ApiError> {
    let path = q.path;
    let bytes = tokio::task::spawn_blocking(move || eng.read_sync_resource(&path)).await??;
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        bytes,
    )
        .into_response())
}

async fn upload_sync_resource(
    State(eng): State<Arc<RigEngine>>,
    Query(q): Query<SyncResourceQuery>,
    body: Bytes,
) -> ApiResult {
    let path = q.path;
    let (clean_path, hash, written) =
        tokio::task::spawn_blocking(move || eng.write_sync_resource(&path, &body)).await??;
    Ok(Json(json!({
        "ok": true,
        "path": clean_path,
        "hash": hash,
        "written": written,
    })))
}

// ---- WebSocket Live Stream ----

async fn ws_handler(ws: WebSocketUpgrade, State(eng): State<Arc<RigEngine>>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, eng))
}

async fn handle_ws(socket: WebSocket, eng: Arc<RigEngine>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = eng.subscribe();
    let mut fast_mode = eng.is_fast_telemetry_needed();
    let mut meter_tick = tokio::time::interval(Duration::from_millis(if fast_mode { 60 } else { 250 }));

    loop {
        tokio::select! {
            _ = meter_tick.tick() => {
                let want_fast = eng.is_fast_telemetry_needed();
                if want_fast != fast_mode {
                    fast_mode = want_fast;
                    meter_tick = tokio::time::interval(Duration::from_millis(if fast_mode { 60 } else { 250 }));
                    meter_tick.tick().await;
                }
                let ev = ServerEvent::Telemetry(eng.telemetry());
                if let Ok(txt) = serde_json::to_string(&ev) {
                    if sender.send(Message::Text(txt.into())).await.is_err() {
                        break;
                    }
                }
            }
            Ok(ev) = rx.recv() => {
                if let Ok(txt) = serde_json::to_string(&ev) {
                    if sender.send(Message::Text(txt.into())).await.is_err() {
                        break;
                    }
                }
            }
            msg = receiver.next() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
