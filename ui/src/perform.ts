import { apiPost, connectWs, getState } from "./api/client";
import { escapeHtml } from "./knobs";
import { isGlobalEqOpen, openGlobalEqModal, updateGlobalEqSpectrum } from "./modals";
import { TunerOverlay } from "./tuner";
import type { FullStateDto, TelemetryFrame } from "./types";

let state: FullStateDto | null = null;
let wsConnected = false;
const tuner = new TunerOverlay();
const root = document.getElementById("performApp") as HTMLElement;

function applyTheme(theme: string) {
  if (theme === "dark") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", theme);
}

async function refresh() {
  try {
    state = await getState();
    applyTheme(state.config.theme || "dark");
    render();
  } catch (e) {
    root.innerHTML = `<div class="empty-cta" style="margin-top:80px">
      <h2>Connecting to RigBuilder…</h2>
      <div>${escapeHtml(String(e))}</div>
    </div>`;
  }
}

function updateTelemetry(t: TelemetryFrame) {
  const pill = document.getElementById("perfLiveText");
  if (pill) {
    pill.textContent = t.audio_running
      ? `Live · ${t.cpu_percent.toFixed(0)}% CPU`
      : "Idle";
  }
  tuner.update(t.tuner);
}

function render() {
  if (!state) return;
  const s = state;
  const rig = s.rig;
  const activeSl = s.setlists.find((x) => x.id === s.active_setlist_id);
  const ordered = activeSl
    ? activeSl.rig_ids.map((id) => s.rigs.find((r) => r.id === id)).filter((x): x is NonNullable<typeof x> => !!x)
    : s.rigs;
  const curIdx = Math.max(0, ordered.findIndex((r) => r.id === rig.id));
  const nextRig = ordered.length > 1 ? ordered[(curIdx + 1) % ordered.length] : null;

  root.innerHTML = `
    <div class="perf-shell">
      <div class="perf-top">
        <div style="display:flex;align-items:center;gap:12px">
          <a href="/" class="btn">Edit</a>
          <span class="label-xs" style="font-size:12px">${escapeHtml(activeSl ? activeSl.name : "ALL RIGS")}</span>
        </div>
        <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
          <button type="button" class="btn ${isGlobalEqOpen() ? "active-pill" : ""}" id="perfEq" title="Global 4-Band Parametric EQ (${s.config.global_eq.enabled ? "On" : "Off"})">EQ</button>
          <span class="btn" style="cursor:default;font-variant-numeric:tabular-nums">${rig.tempo_bpm.toFixed(1)} BPM</span>
          <button type="button" class="btn" id="perfTheme">◐</button>
          <button type="button" class="btn ${tuner.isOpen() ? "active-pill" : ""}" id="perfTuner">Tuner</button>
          <span class="conn-pill ${wsConnected ? "" : "off"}" id="perfConn">
            <span class="dot"></span>
            <span id="perfLiveText">Live</span>
          </span>
        </div>
      </div>

      <div class="perf-center">
        <button type="button" class="perf-arrow" id="perfPrev" title="Previous rig (←)">‹</button>
        <div class="perf-hero">
          <div class="perf-counter">${curIdx + 1} / ${Math.max(1, ordered.length)}</div>
          <h1 class="perf-title">${escapeHtml(rig.name)}</h1>
          <div class="perf-next">${nextRig ? `Next: ${escapeHtml(nextRig.name)}` : ""}</div>
        </div>
        <button type="button" class="perf-arrow" id="perfNext" title="Next rig (→)">›</button>
      </div>

      <div class="perf-pads">
        ${rig.footswitches
          .map((fs, i) => {
            let lit = false;
            let sub = "UNASSIGNED";
            if (fs.mode === "stomp" && fs.target_slot !== null) {
              const target = rig.slots[fs.target_slot];
              lit = !!target?.enabled;
              sub = target ? target.name : `SLOT ${fs.target_slot + 1}`;
            } else if (fs.mode === "scene") {
              lit = s.active_scene === i;
              sub = "SCENE";
            }
            return `
              <button type="button" class="fs-pad ${lit ? "lit" : ""}" data-fs="${i}" style="--c:${escapeHtml(fs.color)}">
                <span class="fs-num">${i + 1}</span>
                <span class="fs-label">${escapeHtml(fs.label)}</span>
                <span class="fs-sub">${escapeHtml(sub)}</span>
              </button>
            `;
          })
          .join("")}
      </div>
    </div>
  `;

  document.getElementById("perfPrev")?.addEventListener("click", () => apiPost("/api/rigs/step", { delta: -1 }));
  document.getElementById("perfNext")?.addEventListener("click", () => apiPost("/api/rigs/step", { delta: 1 }));
  document.getElementById("perfEq")?.addEventListener("click", () => openGlobalEqModal(s));
  document.getElementById("perfTuner")?.addEventListener("click", () => { tuner.toggle(); render(); });
  document.getElementById("perfTheme")?.addEventListener("click", () => {
    const order = ["dark", "contrast", "sunlight"];
    const next = order[(order.indexOf(s.config.theme || "dark") + 1) % order.length];
    apiPost("/api/config/theme", { theme: next });
  });

  document.querySelectorAll<HTMLButtonElement>(".fs-pad").forEach((pad) => {
    pad.addEventListener("click", () => {
      apiPost("/api/footswitches/trigger", { index: parseInt(pad.dataset.fs!, 10) });
    });
  });
}

document.addEventListener("keydown", (e) => {
  if (e.key === "ArrowLeft") apiPost("/api/rigs/step", { delta: -1 });
  else if (e.key === "ArrowRight") apiPost("/api/rigs/step", { delta: 1 });
  else if (e.key === "t" || e.key === "T") { tuner.toggle(); render(); }
  else if (e.key === "Escape" && tuner.isOpen()) { tuner.close(); render(); }
  else if (e.key >= "1" && e.key <= "9") {
    apiPost("/api/footswitches/trigger", { index: parseInt(e.key, 10) - 1 });
  }
});

// Request Wake Lock on tablets/stage browsers
if ("wakeLock" in navigator) {
  (navigator as unknown as { wakeLock: { request: (t: string) => Promise<unknown> } }).wakeLock
    .request("screen")
    .catch(() => {});
}

connectWs({
  onStateChanged: () => refresh(),
  onTelemetry: (t) => {
    updateTelemetry(t);
    updateGlobalEqSpectrum(t.spectrum_db);
  },
  onConnectionChange: (c) => {
    wsConnected = c;
    document.getElementById("perfConn")?.classList.toggle("off", !c);
  },
});

refresh();
