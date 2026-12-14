import { apiPost, connectWs, getState } from "./api/client";
import { escapeHtml } from "./knobs";
import { isGlobalEqOpen, openAssignModal, openGlobalEqModal, updateGlobalEqSpectrum } from "./modals";
import { TunerOverlay } from "./tuner";
import { slotDisplayName, type ExpressionPedalAssignment, type FullStateDto, type TelemetryFrame } from "./types";

let state: FullStateDto | null = null;
let wsConnected = false;
let draggingPedal = false;
const CPU_UI_REFRESH_MS = 500;
let lastCpuUiUpdateMs = 0;
let lastPerfLiveText = "Live";
let perfTapTimes: number[] = [];

function pulsePerfTempoLed(bpm?: number) {
  const beatMs = `${(60000 / Math.max(30, Math.min(260, bpm || state?.rig.tempo_bpm || 120))).toFixed(1)}ms`;
  const led = document.getElementById("perfTempoLed");
  if (!led) return;
  led.style.setProperty("--beat-ms", beatMs);
  led.style.animation = "none";
  void led.offsetWidth;
  led.style.animation = "";
}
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
      <h2>Connecting to RigFoundry…</h2>
      <div>${escapeHtml(String(e))}</div>
    </div>`;
  }
}

function updateTelemetry(t: TelemetryFrame) {
  const now = performance.now();
  if (now - lastCpuUiUpdateMs >= CPU_UI_REFRESH_MS) {
    lastCpuUiUpdateMs = now;
    lastPerfLiveText = t.audio_running
      ? `Live · ${t.cpu_percent.toFixed(0)}% CPU`
      : "Idle";
    const pill = document.getElementById("perfLiveText");
    if (pill) {
      pill.textContent = lastPerfLiveText;
    }
  }
  tuner.update(t.tuner);
}

function padGridCols(count: number): number {
  if (count <= 1) return 1;
  if (count === 2) return 2;
  if (count === 3 || count === 6) return 3;
  if (count === 4 || count === 7 || count === 8 || count === 12 || count === 16) return 4;
  return 5; // 5, 9, 10, 11, 13, 14, 15
}

function expTargetSubtitle(s: FullStateDto, ep: ExpressionPedalAssignment): string {
  if (ep.mode === "output_level") return "OUTPUT VOLUME";
  if (ep.mode === "slot_param" && ep.target_slot !== null && ep.target_param !== null) {
    const blk = s.rig.slots[ep.target_slot];
    const rt = s.slot_runtimes[ep.target_slot];
    const p = rt?.params.find((x) => x.index === ep.target_param);
    const pName = blk?.param_labels?.[String(ep.target_param)] || p?.name || `Param ${ep.target_param + 1}`;
    return blk ? `${slotDisplayName(blk)} · ${pName}` : pName;
  }
  return "UNASSIGNED";
}

function expReadout(ep: ExpressionPedalAssignment): string {
  if (ep.mode === "output_level") {
    const db = ep.min_value + (ep.max_value - ep.min_value) * ep.value;
    return `${db.toFixed(1)} dB`;
  }
  if (ep.mode === "slot_param") {
    const scaled = ep.min_value + (ep.max_value - ep.min_value) * ep.value;
    return `${Math.round(scaled * 100)}%`;
  }
  return `${Math.round(ep.value * 100)}%`;
}

function render() {
  if (!state) return;
  const s = state;
  // Sync full-screen Chromatic Tuner overlay when toggled via MIDI or another LAN client
  tuner.syncFromServer(Boolean(s.tuner_active));
  const isLearningTuner = s.midi_learn_target?.type === "tuner_toggle";
  const rig = s.rig;
  const pedals = rig.expression_pedals || [];
  const activeSl = s.setlists.find((x) => x.id === s.active_setlist_id);
  const ordered = activeSl
    ? activeSl.rig_ids.map((id) => s.rigs.find((r) => r.id === id)).filter((x): x is NonNullable<typeof x> => !!x)
    : s.rigs;
  const curIdx = Math.max(0, ordered.findIndex((r) => r.id === rig.id));
  const nextRig = ordered.length > 1 ? ordered[(curIdx + 1) % ordered.length] : null;
  const cols = padGridCols(rig.footswitches.length);

  root.innerHTML = `
    <div class="perf-shell">
      <div class="perf-top">
        <div style="display:flex;align-items:center;gap:12px">
          <a href="/" class="btn">Edit</a>
          <span class="label-xs" style="font-size:12px">${escapeHtml(activeSl ? activeSl.name : "ALL RIGS")}</span>
        </div>
        <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
          <button type="button" class="btn" id="perfAssign">Assign / MIDI</button>
          <button type="button" class="btn ${isGlobalEqOpen() ? "active-pill" : ""}" id="perfEq" title="Global 4-Band Parametric EQ (${s.config.global_eq.enabled ? "On" : "Off"})">EQ</button>
          <button type="button" class="btn ${s.midi_learn_target?.type === "tap_tempo" ? "warn-pill" : ""}" id="perfTempo" style="display:inline-flex;align-items:center;gap:7px;font-variant-numeric:tabular-nums" title="Tap Tempo (4 taps) · Right-click to MIDI Learn CC">
            <span class="tempo-led" id="perfTempoLed" style="--beat-ms:${(60000 / Math.max(30, Math.min(260, rig.tempo_bpm || 120))).toFixed(1)}ms" aria-hidden="true"></span>
            <span>${s.midi_learn_target?.type === "tap_tempo" ? "Tap (MIDI…)" : `${rig.tempo_bpm.toFixed(1)} BPM`}</span>
          </button>
          <button type="button" class="btn" id="perfTheme">◐</button>
          <button type="button" class="btn ${isLearningTuner ? "warn-pill" : tuner.isOpen() ? "active-pill" : ""}" id="perfTuner" title="Chromatic Tuner (T) · Right-click to MIDI Learn">${isLearningTuner ? "Tuner (MIDI…)" : "Tuner"}</button>
          <span class="conn-pill ${wsConnected ? "" : "off"}" id="perfConn">
            <span class="dot"></span>
            <span id="perfLiveText">${escapeHtml(lastPerfLiveText)}</span>
          </span>
        </div>
      </div>

      <div class="perf-center">
        <button type="button" class="perf-arrow" id="perfPrev" title="Previous rig (←)">‹</button>
        <div class="perf-hero" style="--rig-c:${escapeHtml(rig.color)}">
          <div class="perf-counter">
            <span class="color-dot" style="width:10px;height:10px;background:${escapeHtml(rig.color)};color:${escapeHtml(rig.color)};display:inline-block;vertical-align:middle;margin-right:7px"></span>
            ${curIdx + 1} / ${Math.max(1, ordered.length)}
          </div>
          <h1 class="perf-title">${escapeHtml(rig.name)}</h1>
          <div class="perf-next">${nextRig ? `Next: ${escapeHtml(nextRig.name)}` : ""}</div>
        </div>
        <button type="button" class="perf-arrow" id="perfNext" title="Next rig (→)">›</button>
      </div>

      <div class="perf-deck ${pedals.length > 0 ? "has-exp" : ""}">
        <div class="perf-pads" style="--cols:${cols}">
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
              const keyLabel = i === 9 ? "10 · [0]" : String(i + 1);
              return `
                <button type="button" class="fs-pad ${lit ? "lit" : ""} ${rig.footswitches.length >= 7 ? "compact" : ""}" data-fs="${i}" style="--c:${escapeHtml(fs.color)}">
                  <span class="fs-num">${keyLabel}</span>
                  <span class="fs-label">${escapeHtml(fs.label)}</span>
                  <span class="fs-sub">${escapeHtml(sub)}</span>
                </button>
              `;
            })
            .join("")}
        </div>

        ${
          pedals.length > 0
            ? `<div class="perf-exps">
                ${pedals
                  .map((ep, idx) => {
                    const pct = Math.round(Math.max(0, Math.min(1, ep.value)) * 100);
                    const hasAe = !!ep.auto_engage && ep.mode === "slot_param" && ep.target_slot !== null;
                    const aeEngaged = hasAe ? !!rig.slots[ep.target_slot!]?.enabled : false;
                    const aePosPct = Math.round((ep.auto_engage_position ?? 0.05) * 100);
                    return `
                      <div class="exp-treadle" data-exp="${idx}" style="--c:${escapeHtml(ep.color)}">
                        <div class="exp-head">
                          <span class="exp-badge">EXP ${idx + 1}${hasAe ? ` <span class="exp-ae-pill ${aeEngaged ? "on" : ""}">${aeEngaged ? "AUTO ON" : "AUTO OFF"}</span>` : ""}</span>
                          <strong class="exp-readout" data-exp-val="${idx}">${escapeHtml(expReadout(ep))}</strong>
                        </div>
                        <div class="exp-track" data-exp-track="${idx}" title="Drag up/down (Toe/Heel)">
                          <div class="exp-fill" data-exp-fill="${idx}" style="height:${pct}%"></div>
                          ${hasAe ? `<div class="exp-ae-mark" style="bottom:${aePosPct}%" title="Auto-Engage threshold (${aePosPct}%)"></div>` : ""}
                          <div class="exp-thumb" data-exp-thumb="${idx}" style="bottom:${pct}%"></div>
                        </div>
                        <div class="exp-foot">
                          <div class="exp-label">${escapeHtml(ep.label)}</div>
                          <div class="exp-sub">${escapeHtml(expTargetSubtitle(s, ep))}</div>
                        </div>
                      </div>
                    `;
                  })
                  .join("")}
              </div>`
            : ""
        }
      </div>
    </div>
  `;

  const stepPerfRig = (delta: number) => {
    const hero = root.querySelector<HTMLElement>(".perf-hero");
    if (hero) hero.style.opacity = "0.55";
    apiPost("/api/rigs/step", { delta })
      .catch(() => {})
      .finally(() => {
        const h = root.querySelector<HTMLElement>(".perf-hero");
        if (h) h.style.opacity = "";
      });
  };

  document.getElementById("perfPrev")?.addEventListener("click", () => stepPerfRig(-1));
  document.getElementById("perfNext")?.addEventListener("click", () => stepPerfRig(1));
  document.getElementById("perfAssign")?.addEventListener("click", () => openAssignModal(s));
  document.getElementById("perfEq")?.addEventListener("click", () => openGlobalEqModal(s));
  const perfTempoBtn = document.getElementById("perfTempo");
  perfTempoBtn?.addEventListener("click", () => {
    if (state?.midi_learn_target?.type === "tap_tempo") {
      apiPost("/api/midi/learn/cancel", {}).catch(() => {});
      return;
    }
    const now = performance.now();
    if (perfTapTimes.length > 0 && now - perfTapTimes[perfTapTimes.length - 1] > 2200) perfTapTimes = [];
    perfTapTimes.push(now);
    if (perfTapTimes.length > 4) perfTapTimes.shift();
    if (perfTapTimes.length >= 2) {
      const span = perfTapTimes[perfTapTimes.length - 1] - perfTapTimes[0];
      const avg = span / (perfTapTimes.length - 1);
      const bpm = Math.max(30, Math.min(260, Math.round((60000 / avg) * 10) / 10));
      pulsePerfTempoLed(bpm);
      apiPost("/api/rigs/tempo", { bpm }).catch(() => {});
    } else {
      pulsePerfTempoLed();
    }
  });
  perfTempoBtn?.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    if (state?.midi_learn_target?.type === "tap_tempo") {
      apiPost("/api/midi/learn/cancel", {}).catch(() => {});
      return;
    }
    apiPost("/api/midi/learn/start", { target: { type: "tap_tempo" } }).catch(() => {});
  });
  const perfTunerBtn = document.getElementById("perfTuner");
  perfTunerBtn?.addEventListener("click", () => {
    if (state?.midi_learn_target?.type === "tuner_toggle") {
      apiPost("/api/midi/learn/cancel", {}).catch(() => {});
      return;
    }
    tuner.toggle();
    render();
  });
  perfTunerBtn?.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    if (state?.midi_learn_target?.type === "tuner_toggle") {
      apiPost("/api/midi/learn/cancel", {}).catch(() => {});
      return;
    }
    apiPost("/api/midi/learn/start", { target: { type: "tuner_toggle" } }).catch(() => {});
  });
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

  // Wire touch/pointer dragging on virtual expression pedal treadles
  document.querySelectorAll<HTMLElement>("[data-exp-track]").forEach((track) => {
    const idx = parseInt(track.dataset.expTrack!, 10);
    const fill = root.querySelector<HTMLElement>(`[data-exp-fill="${idx}"]`);
    const thumb = root.querySelector<HTMLElement>(`[data-exp-thumb="${idx}"]`);
    const readout = root.querySelector<HTMLElement>(`[data-exp-val="${idx}"]`);

    let inFlight = false;
    let pendingVal: number | null = null;
    let pendingCommit = false;

    const flush = () => {
      if (inFlight || pendingVal === null) return;
      const v = pendingVal;
      const commit = pendingCommit;
      pendingVal = null;
      pendingCommit = false;
      inFlight = true;
      apiPost("/api/expression/move", { index: idx, value: v, live: !commit })
        .catch(() => {})
        .finally(() => {
          inFlight = false;
          if (pendingVal !== null) flush();
        });
    };

    const setFromClientY = (clientY: number, commit: boolean) => {
      const rect = track.getBoundingClientRect();
      const norm = Math.max(0, Math.min(1, 1 - (clientY - rect.top) / Math.max(1, rect.height)));
      const ep = pedals[idx];
      ep.value = norm;
      const pct = `${(norm * 100).toFixed(1)}%`;
      if (fill) fill.style.height = pct;
      if (thumb) thumb.style.bottom = pct;
      if (readout) readout.textContent = expReadout(ep);
      pendingVal = norm;
      if (commit) pendingCommit = true;
      flush();
    };

    track.addEventListener("pointerdown", (downEv) => {
      if (downEv.button !== 0) return;
      downEv.preventDefault();
      draggingPedal = true;
      setFromClientY(downEv.clientY, false);

      const onMove = (ev: PointerEvent) => {
        ev.preventDefault();
        setFromClientY(ev.clientY, false);
      };
      const onUp = (ev: PointerEvent) => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onUp);
        draggingPedal = false;
        setFromClientY(ev.clientY, true);
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onUp);
    });
  });
}

document.addEventListener("keydown", (e) => {
  if ((e.target as HTMLElement)?.matches("input, textarea, select")) return;
  if (e.key === "ArrowLeft") apiPost("/api/rigs/step", { delta: -1 });
  else if (e.key === "ArrowRight") apiPost("/api/rigs/step", { delta: 1 });
  else if (e.key === "t" || e.key === "T") { tuner.toggle(); render(); }
  else if (e.key === "Escape" && tuner.isOpen()) { tuner.close(); render(); }
  else if (e.key >= "1" && e.key <= "9") {
    apiPost("/api/footswitches/trigger", { index: parseInt(e.key, 10) - 1 });
  } else if (e.key === "0") {
    apiPost("/api/footswitches/trigger", { index: 9 });
  }
});

// Request Wake Lock on tablets/stage browsers
if ("wakeLock" in navigator) {
  (navigator as unknown as { wakeLock: { request: (t: string) => Promise<unknown> } }).wakeLock
    .request("screen")
    .catch(() => {});
}

connectWs({
  onStateChanged: () => {
    if (!draggingPedal) refresh();
  },
  onTelemetry: (t) => {
    updateTelemetry(t);
    updateGlobalEqSpectrum(t.spectrum_db);
  },
  onMidi: (m) => {
    if (!state) return;
    const isTap = (state.config.midi_bindings || []).some(
      (b) =>
        b.target?.type === "tap_tempo" &&
        b.trigger.kind === m.trigger.kind &&
        b.trigger.channel === m.trigger.channel &&
        ((b.trigger.kind === "cc" && m.trigger.kind === "cc" && b.trigger.controller === m.trigger.controller) ||
          (b.trigger.kind === "note" && m.trigger.kind === "note" && b.trigger.note === m.trigger.note) ||
          (b.trigger.kind === "program_change" &&
            m.trigger.kind === "program_change" &&
            b.trigger.program === m.trigger.program)),
    );
    if (isTap) pulsePerfTempoLed();
  },
  onConnectionChange: (c) => {
    wsConnected = c;
    document.getElementById("perfConn")?.classList.toggle("off", !c);
  },
});

refresh();
