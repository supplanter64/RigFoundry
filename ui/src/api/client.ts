import type { FullStateDto, MidiEventMsg, PluginDescriptor, TelemetryFrame } from "../types";

// Detect whether we are inside Tauri's bundled app (tauri:// or https://tauri.localhost)
// vs. Vite dev server / LAN browser where relative /api & /ws hit the server directly.
function resolveBaseUrl(): string {
  const proto = window.location.protocol;
  const host = window.location.hostname;
  if (proto === "tauri:" || host === "tauri.localhost") {
    return "http://127.0.0.1:8787";
  }
  return "";
}

const BASE = resolveBaseUrl();

export function showToast(msg: string, ok = false) {
  const el = document.getElementById("toast");
  if (!el) return;
  el.textContent = msg;
  el.className = ok ? "toast ok" : "toast";
  el.hidden = false;
  window.clearTimeout((el as unknown as { _t?: number })._t);
  (el as unknown as { _t?: number })._t = window.setTimeout(() => {
    el.hidden = true;
  }, 3200);
}

export async function apiGet<T>(path: string): Promise<T> {
  const res = await fetch(`${BASE}${path}`);
  const data = await res.json();
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data as T;
}

export async function apiPost<T = { ok: boolean }>(path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: body !== undefined ? JSON.stringify(body) : "{}",
  });
  const data = await res.json();
  if (!res.ok) {
    const err = data.error || `HTTP ${res.status}`;
    showToast(err, false);
    throw new Error(err);
  }
  return data as T;
}

export const getState = () => apiGet<FullStateDto>("/api/state");
export const getAudioDevices = () => apiGet<FullStateDto["audio_devices"]>("/api/audio/devices");
export const getPlugins = () => apiGet<PluginDescriptor[]>("/api/plugins");
export const rescanPlugins = () => apiPost<PluginDescriptor[]>("/api/plugins/rescan");
export interface CaptureFileEntry {
  name: string;
  folder: string;
  rel_dir?: string;
  root_id?: string;
  root_label?: string;
  kind: "nam" | "wav";
  path: string;
  size_bytes?: number;
  favorite?: boolean;
  recent_rank?: number | null;
}

export interface CaptureLibraryRoot {
  id: string;
  label: string;
  path: string;
  exists: boolean;
  removable: boolean;
  file_count: number;
}

export type CaptureKind = "nam" | "wav" | "reverb";

export const getIrFiles = (kind?: CaptureKind) =>
  apiGet<{
    files: CaptureFileEntry[];
    roots?: CaptureLibraryRoot[];
    dir: string;
    external_ref_count?: number;
    legacy_dir_count?: number;
    local_plugins_dir?: string;
  }>(kind ? `/api/ir-files?kind=${kind}` : "/api/ir-files");

export const addLibraryDir = (kind: CaptureKind, path: string) =>
  apiPost<{ ok: boolean; path: string }>("/api/files/library/add", { kind, path });

export const removeLibraryDir = (kind: CaptureKind, path: string) =>
  apiPost<{ ok: boolean }>("/api/files/library/remove", { kind, path });

export const importCaptureFolder = (kind: CaptureKind, source_path: string, subfolder?: string) =>
  apiPost<{ ok: boolean; imported: number; skipped: number; target_folder: string }>("/api/files/import-folder", {
    kind,
    source_path,
    subfolder,
  });

export async function uploadCaptureFile(
  kind: CaptureKind,
  file: File,
  subfolder?: string,
): Promise<{ ok: boolean; path: string; name: string; created: boolean }> {
  const qs = new URLSearchParams({ kind, name: file.name });
  if (subfolder) qs.set("subfolder", subfolder);
  const res = await fetch(`${BASE}/api/files/upload?${qs.toString()}`, {
    method: "POST",
    headers: { "Content-Type": "application/octet-stream" },
    body: file,
  });
  const data = await res.json();
  if (!res.ok) {
    const err = data.error || `HTTP ${res.status}`;
    showToast(err, false);
    throw new Error(err);
  }
  return data;
}

export const consolidateCaptureLibrary = (import_legacy_dirs = true) =>
  apiPost<{
    ok: boolean;
    files_copied: number;
    files_relinked: number;
    rigs_updated: number;
    presets_updated: number;
    legacy_dirs_cleared: number;
    missing_files: string[];
  }>("/api/files/consolidate", { import_legacy_dirs });

export const deleteCaptureFile = (path: string) =>
  apiPost<{ ok: boolean; name: string }>("/api/files/delete", { path });

export const toggleCaptureFavorite = (path: string) =>
  apiPost<{ ok: boolean; favorite: boolean }>("/api/files/favorite", { path });

export const pickFolder = (prompt?: string) =>
  apiPost<{ ok: boolean; path?: string; cancelled?: boolean; unsupported?: boolean }>(
    "/api/files/pick-folder",
    { prompt },
  );

export interface DiFileEntry {
  name: string;
  folder: string;
  path: string;
  deletable?: boolean;
}

export const getDiFiles = () => apiGet<{ files: DiFileEntry[]; dir: string }>("/api/audio/di-files");

export const renameDiFile = (path: string, name: string) =>
  apiPost<{ ok: boolean; name: string; path: string }>("/api/audio/di-files/rename", { path, name });

export const deleteDiFile = (path: string) =>
  apiPost<{ ok: boolean; name: string }>("/api/audio/di-files/delete", { path });

export const restartAudioEngine = () =>
  apiPost<{ ok: boolean }>("/api/audio/restart", {});

export async function restartRigFoundry(): Promise<void> {
  showToast("Restarting RigFoundry…", true);
  try {
    await apiPost<{ ok: boolean; restarting: boolean }>("/api/system/restart", {});
  } catch {
    // Process may exit right as response closes — continue polling for reconnect
  }
  const deadline = Date.now() + 20_000;
  // Wait briefly for the old process to exit before polling the new instance
  await new Promise((r) => window.setTimeout(r, 1100));
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${BASE}/api/state`, { cache: "no-store" });
      if (res.ok) {
        window.location.reload();
        return;
      }
    } catch {
      // Still restarting
    }
    await new Promise((r) => window.setTimeout(r, 600));
  }
  showToast("RigFoundry is still restarting — click Retry or reload", false);
}

export async function uploadTestWav(file: File, play = true): Promise<{ ok: boolean; path: string }> {
  const qs = new URLSearchParams({ name: file.name, play: play ? "true" : "false" });
  const res = await fetch(`${BASE}/api/audio/test-wav-upload?${qs.toString()}`, {
    method: "POST",
    headers: { "Content-Type": "application/octet-stream" },
    body: file,
  });
  const data = await res.json();
  if (!res.ok) {
    const err = data.error || `HTTP ${res.status}`;
    showToast(err, false);
    throw new Error(err);
  }
  return data;
}

export interface WsCallbacks {
  onStateChanged: () => void;
  onParamSync?: (slot: number, updates: [number, number][]) => void;
  onTelemetry: (t: TelemetryFrame) => void;
  onMidi?: (m: MidiEventMsg) => void;
  onConnectionChange?: (connected: boolean) => void;
}

export function connectWs(cb: WsCallbacks): () => void {
  let closed = false;
  let ws: WebSocket | null = null;
  let retryTimer: number | null = null;

  const open = () => {
    if (closed) return;
    let wsUrl: string;
    if (BASE) {
      wsUrl = BASE.replace(/^http/, "ws") + "/ws";
    } else {
      const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
      wsUrl = `${proto}//${window.location.host}/ws`;
    }

    ws = new WebSocket(wsUrl);
    ws.onopen = () => cb.onConnectionChange?.(true);
    ws.onclose = () => {
      cb.onConnectionChange?.(false);
      if (!closed) retryTimer = window.setTimeout(open, 1200);
    };
    ws.onerror = () => ws?.close();
    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === "telemetry") {
          cb.onTelemetry(msg as TelemetryFrame);
        } else if (msg.type === "param_sync") {
          cb.onParamSync?.(msg.slot as number, msg.updates as [number, number][]);
        } else if (msg.type === "state_changed") {
          cb.onStateChanged();
        } else if (msg.type === "midi_event") {
          cb.onMidi?.(msg as MidiEventMsg);
        } else if (msg.type === "toast") {
          showToast(msg.message, !!msg.ok);
        }
      } catch {
        // ignore malformed frame
      }
    };
  };

  open();
  return () => {
    closed = true;
    if (retryTimer) window.clearTimeout(retryTimer);
    ws?.close();
  };
}
