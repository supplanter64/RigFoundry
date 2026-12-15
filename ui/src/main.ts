import { apiPost, connectWs, getIrFiles, getState, renameDiFile, restartAudioEngine, restartRigFoundry, showToast, type CaptureFileEntry, type CaptureKind } from "./api/client";
import { isSlotInsideSplit, renderSignalChain, type ChainSelection } from "./chain";
import { blockAccentColor, blockGlyphSvg, CATEGORY_LABEL } from "./icons";
import { createChoiceControl, createKnobControl, createToggleControl, escapeHtml, isAnyControlDragging, isRichDisplayString, onAllDragsEnded, parseLinear, parsePan, parsePercent, type KnobElement } from "./knobs";
import { getActiveUiMode, getActiveUiVisibility, isGlobalEqOpen, openAssignModal, openAudioSettingsModal, openBlockPresetsModal, openCaptureBrowserModal, openConfirmModal, openDiWavModal, openGlobalEqModal, openKnobMapModal, openPluginPicker, openPromptModal, openRenameRigModal, openRenameSlotModal, openSetlistManagerModal, openSyncModal, openUiLayoutModal, openUnsavedChangesModal, updateGlobalEqSpectrum } from "./modals";
import { TunerOverlay } from "./tuner";
import { slotDisplayCategory, slotDisplayName, type FullStateDto, type IrPreviewInfo, type SlotBlock, type TelemetryFrame, type UiMode, type UiVisibilityConfig } from "./types";

let state: FullStateDto | null = null;
let selected: ChainSelection = { kind: "slot", slot: 0 };
let ctrlMode: "auto" | "knobs" | "sliders" = "auto";
let paramQuery = "";
let showAllParams = false;
let drawerOpen = false;
let openPop: null | "history" | "rigMenu" | "tempo" | "lan" | "cpu" | "meters" | "appMenu" = null;
let wsConnected = false;
let tapTimes: number[] = [];
let dismissedDraftBannerRigId: string | null = null;
let allowUnloadWithoutPrompt = false;
let unsavedModalOpen = false;

function formatDraftTime(iso?: string | null): string {
  if (!iso) return "";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return "";
  return dt.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

function guardUnsavedNavigation(
  actionVerb: string,
  targetLabel: string,
  proceed: (discardCurrentDraft: boolean) => void | Promise<void>,
) {
  const s = state;
  if (!s || !s.history.dirty) {
    void proceed(false);
    return;
  }
  if (unsavedModalOpen) return;
  unsavedModalOpen = true;
  openUnsavedChangesModal({
    rigName: s.rig.name,
    draftSavedAt: s.history.draft_saved_at,
    actionVerb,
    targetLabel,
    onSaveAndProceed: async () => {
      unsavedModalOpen = false;
      try {
        await apiPost("/api/rigs/save", {});
      } catch {
        return;
      }
      await proceed(false);
    },
    onKeepDraftAndProceed: async () => {
      unsavedModalOpen = false;
      await proceed(false);
    },
    onDiscardAndProceed: async () => {
      unsavedModalOpen = false;
      await proceed(true);
    },
    onCancel: () => {
      unsavedModalOpen = false;
    },
  });
}

function runGuardedRigSwitch(
  path: string,
  body: Record<string, unknown>,
  targetLabel: string,
) {
  guardUnsavedNavigation("Switch", targetLabel, (discardCurrentDraft) => {
    const pick = document.getElementById("openDrawer");
    if (pick) pick.style.opacity = "0.55";
    return apiPost(path, { ...body, discard_current_draft: discardCurrentDraft })
      .then(() => undefined)
      .catch(() => {})
      .finally(() => {
        const p = document.getElementById("openDrawer");
        if (p) p.style.opacity = "";
      });
  });
}

function runGuardedNewRig() {
  guardUnsavedNavigation("Create", "creating a new rig", (discardCurrentDraft) => {
    openPromptModal(
      "Create New Rig",
      { label: "Rig name", defaultValue: "My New Rig", confirmText: "Create" },
      (name) =>
        apiPost("/api/rigs/new", { name, discard_current_draft: discardCurrentDraft }).then(
          () => undefined,
        ),
    );
  });
}
const CPU_UI_REFRESH_MS = 500;
const METER_TEXT_REFRESH_MS = 160;
const PEAK_HOLD_MS = 1400;
const PEAK_DECAY_DB_PER_SEC = 18;
const CLIP_THRESHOLD_DB = -0.3;
const SOFT_CLIP_GUARD_DB = -0.72; // 20 * log10(0.92)
let lastCpuUiUpdateMs = 0;
let lastMeterTextUpdateMs = 0;
let lastCpuStatText = "0.0% CPU";
let lastTelemetry: TelemetryFrame | null = null;

interface MeterChannelState {
  holdDb: number;
  holdUntil: number;
  maxDb: number;
  clipped: boolean;
  lastUpdateMs: number;
}
function makeMeterChannel(): MeterChannelState {
  return { holdDb: -96, holdUntil: 0, maxDb: -96, clipped: false, lastUpdateMs: 0 };
}
const meterState = {
  in: makeMeterChannel(),
  out: makeMeterChannel(),
  inL: makeMeterChannel(),
  inR: makeMeterChannel(),
  outL: makeMeterChannel(),
  outR: makeMeterChannel(),
  slotIn: makeMeterChannel(),
  slotOut: makeMeterChannel(),
};
let lastMeterSlotIdx = -1;
const lastPaintedMask = new Map<string, string>();
const lastPaintedPeak = new Map<string, string>();

function activeUiMode(): UiMode {
  return getActiveUiMode(state?.config);
}

function activeUiVis(): UiVisibilityConfig {
  return getActiveUiVisibility(state?.config);
}

function isMetersEnabled(): boolean {
  return state?.config.meters_enabled !== false;
}

function isMetersShown(): boolean {
  return isMetersEnabled() && activeUiVis().show_meters;
}

function switchUiMode(nextMode: UiMode) {
  if (!state) return;
  state.config.ui_mode = nextMode;
  setOpenPop(null);
  render();
  apiPost("/api/config/ui", { ui_mode: nextMode }).catch(() => {});
  showToast(`Switched to ${nextMode === "simple" ? "Basic" : "Advanced"} UI`, true);
}

function toggleMetersEnabled() {
  if (!state) return;
  const next = !isMetersEnabled();
  state.config.meters_enabled = next;
  if (!next && openPop === "meters") {
    setOpenPop(null);
  }
  render();
  apiPost("/api/config/meters", { enabled: next }).catch(() => {});
  showToast(next ? "Level meters enabled" : "All level meters disabled (lowest CPU mode)", true);
}

function resetSlotMeterPeaks() {
  for (const ch of [meterState.slotIn, meterState.slotOut]) {
    ch.holdDb = -96;
    ch.holdUntil = 0;
    ch.maxDb = -96;
    ch.clipped = false;
  }
  lastMeterTextUpdateMs = 0;
  lastPaintedPeak.delete("slotMeterInPeak");
  lastPaintedPeak.delete("slotMeterOutPeak");
  if (lastTelemetry) {
    syncMetersDom(lastTelemetry, true);
  }
}

function updateMeterChannel(ch: MeterChannelState, peakDb: number, now: number) {
  const safePeak = Number.isFinite(peakDb) ? peakDb : -96;
  const dtSec = ch.lastUpdateMs > 0 ? Math.min(0.25, Math.max(0, (now - ch.lastUpdateMs) / 1000)) : 0;
  ch.lastUpdateMs = now;
  if (safePeak >= ch.holdDb) {
    ch.holdDb = safePeak;
    ch.holdUntil = now + PEAK_HOLD_MS;
  } else if (now > ch.holdUntil) {
    ch.holdDb = Math.max(safePeak, ch.holdDb - PEAK_DECAY_DB_PER_SEC * dtSec);
  }
  if (safePeak > ch.maxDb) {
    ch.maxDb = safePeak;
  }
  if (safePeak >= CLIP_THRESHOLD_DB) {
    ch.clipped = true;
  }
}

function resetMeterPeaks() {
  for (const ch of Object.values(meterState)) {
    ch.holdDb = -96;
    ch.holdUntil = 0;
    ch.maxDb = -96;
    ch.clipped = false;
  }
  lastMeterTextUpdateMs = 0;
  lastPaintedPeak.clear();
  if (lastTelemetry) {
    syncMetersDom(lastTelemetry, true);
  } else {
    for (const id of ["clipInLed", "clipOutLed", "mpInLClip", "mpInRClip", "mpOutLClip", "mpOutRClip", "ioInClip", "ioOutClip"]) {
      document.getElementById(id)?.classList.remove("lit");
    }
  }
}

function formatDbShort(db: number): string {
  if (!Number.isFinite(db) || db <= -59.5) return "-∞";
  if (db >= -0.05) return "0.0";
  return db.toFixed(1);
}

function formatSignedDb(db: number): string {
  if (!Number.isFinite(db)) return "—";
  return `${db >= 0 ? "+" : ""}${db.toFixed(1)} dB`;
}

const CAL_TICKS = [-60, -48, -36, -24, -12, -6, 0] as const;
function renderCalRulerHtml(): string {
  return `<div class="cal-ruler">${CAL_TICKS.map((db) => {
    const pct = dbToMeterPct(db).toFixed(1);
    const cls = db === 0 ? "tick end" : db === -60 ? "tick start" : "tick";
    return `<span class="${cls}" style="left:${pct}%">${db}</span>`;
  }).join("")}</div>`;
}

const tuner = new TunerOverlay();
const captureListCache: Partial<Record<CaptureKind, { ts: number; files: CaptureFileEntry[] }>> = {};

function renderSpaceIrSvg(
  pv: IrPreviewInfo,
  preDelayNorm: number,
  lengthNorm: number,
  reverse: boolean,
): string {
  const W = 640;
  const H = 112;
  const midY = H / 2;
  const amp = 45;
  const dur = Math.max(0.05, pv.duration_secs || 2.0);
  const pdSecs = Math.max(0, Math.min(1, preDelayNorm)) * 0.25;
  const totalSecs = dur + pdSecs;
  const pdX = (pdSecs / totalSecs) * W;
  const irW = Math.max(20, W - pdX);
  const lengthFrac = 0.1 + Math.max(0, Math.min(1, lengthNorm)) * 0.9;
  const fadeStart = lengthFrac * 0.62;

  const envWeight = (u: number): number => {
    if (lengthFrac >= 0.999) return 1.0;
    if (u >= lengthFrac) return 0.0;
    if (u <= fadeStart) return 1.0;
    const t = Math.max(0, Math.min(1, (u - fadeStart) / Math.max(1e-4, lengthFrac - fadeStart)));
    return 0.5 * (1 + Math.cos(Math.PI * t));
  };

  const rawL = pv.peaks_l && pv.peaks_l.length > 0 ? pv.peaks_l : [0.5, 0.2, 0.05];
  const rawR = pv.peaks_r && pv.peaks_r.length > 0 ? pv.peaks_r : rawL;
  const n = rawL.length;
  const peaksL = reverse ? rawL.slice().reverse() : rawL;
  const peaksR = reverse ? rawR.slice().reverse() : rawR;

  const ghostTop: string[] = [];
  const ghostBot: string[] = [];
  const activeTop: string[] = [];
  const activeBot: string[] = [];
  const envLine: string[] = [];

  for (let i = 0; i < n; i++) {
    const u = n > 1 ? i / (n - 1) : 0;
    const x = pdX + u * irW;
    const pl = Math.max(0, Math.min(1, peaksL[i] || 0));
    const pr = Math.max(0, Math.min(1, peaksR[i] || 0));
    const w = envWeight(u);

    ghostTop.push(`${x.toFixed(1)},${(midY - pl * amp).toFixed(1)}`);
    ghostBot.push(`${x.toFixed(1)},${(midY + pr * amp).toFixed(1)}`);

    activeTop.push(`${x.toFixed(1)},${(midY - pl * w * amp).toFixed(1)}`);
    activeBot.push(`${x.toFixed(1)},${(midY + pr * w * amp).toFixed(1)}`);
    envLine.push(`${x.toFixed(1)},${(midY - w * amp).toFixed(1)}`);
  }

  const cutX = pdX + lengthFrac * irW;
  const ghostPoly = `${ghostTop.join(" ")} ${ghostBot.reverse().join(" ")}`;
  const activeLPoly = `${pdX.toFixed(1)},${midY} ${activeTop.join(" ")} ${(pdX + irW).toFixed(1)},${midY}`;
  const activeRPoly = `${pdX.toFixed(1)},${midY} ${activeBot.join(" ")} ${(pdX + irW).toFixed(1)},${midY}`;

  // Subtle vertical time gridlines
  const gridLines = [0.25, 0.5, 0.75]
    .map((f) => `<line x1="${(f * W).toFixed(1)}" y1="0" x2="${(f * W).toFixed(1)}" y2="${H}" stroke="rgba(255,255,255,0.06)" stroke-dasharray="3,4" />`)
    .join("");

  return `
    <svg class="space-ir-svg" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true">
      <defs>
        <linearGradient id="spGradL" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#3ddc97" stop-opacity="0.92" />
          <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.30" />
        </linearGradient>
        <linearGradient id="spGradR" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.30" />
          <stop offset="100%" stop-color="#60a5fa" stop-opacity="0.88" />
        </linearGradient>
      </defs>
      ${gridLines}
      <line x1="0" y1="${midY}" x2="${W}" y2="${midY}" stroke="rgba(255,255,255,0.14)" stroke-width="1" />
      ${
        pdX > 1.5
          ? `<rect x="0" y="0" width="${pdX.toFixed(1)}" height="${H}" fill="rgba(245,158,11,0.14)" />
             <line x1="${pdX.toFixed(1)}" y1="0" x2="${pdX.toFixed(1)}" y2="${H}" stroke="#f59e0b" stroke-width="1.5" stroke-dasharray="4,3" />`
          : ""
      }
      <polygon points="${ghostPoly}" fill="rgba(148,163,184,0.14)" />
      <polygon points="${activeLPoly}" fill="url(#spGradL)" />
      <polygon points="${activeRPoly}" fill="url(#spGradR)" />
      ${
        lengthFrac < 0.999
          ? `<rect x="${cutX.toFixed(1)}" y="0" width="${Math.max(0, W - cutX).toFixed(1)}" height="${H}" fill="rgba(6,8,12,0.52)" />
             <line x1="${cutX.toFixed(1)}" y1="0" x2="${cutX.toFixed(1)}" y2="${H}" stroke="rgba(245,158,11,0.75)" stroke-width="1.5" />`
          : ""
      }
      <polyline points="${envLine.join(" ")}" fill="none" stroke="#f59e0b" stroke-width="1.8" stroke-opacity="0.85" />
    </svg>
  `;
}

function renderSpaceEqSvg(
  lowCutNorm: number,
  highCutNorm: number,
  lowShelfNorm: number,
  highShelfNorm: number,
  sr: number,
): string {
  const W = 280;
  const H = 112;
  const fs = Math.max(8000, sr || 48000);
  const hpHz = 20 * Math.pow(50, Math.max(0, Math.min(1, lowCutNorm)));
  const lpHz = 1000 * Math.pow(20, Math.max(0, Math.min(1, highCutNorm)));
  const lsDb = -12 + Math.max(0, Math.min(1, lowShelfNorm)) * 18;
  const hsDb = -12 + Math.max(0, Math.min(1, highShelfNorm)) * 18;

  type Bq = { b0: number; b1: number; b2: number; a1: number; a2: number };
  const makeBq = (mode: "hp" | "lp" | "ls" | "hs", fc: number, gainDb: number): Bq => {
    const w0 = (2 * Math.PI * Math.min(fc, fs * 0.46)) / fs;
    const cosw = Math.cos(w0);
    const sinw = Math.sin(w0);
    const alpha = sinw / (2 * 0.7071);
    const A = Math.pow(10, gainDb / 40);
    let b0 = 1, b1 = 0, b2 = 0, a0 = 1, a1 = 0, a2 = 0;
    if (mode === "hp") {
      b0 = (1 + cosw) / 2; b1 = -(1 + cosw); b2 = (1 + cosw) / 2;
      a0 = 1 + alpha; a1 = -2 * cosw; a2 = 1 - alpha;
    } else if (mode === "lp") {
      b0 = (1 - cosw) / 2; b1 = 1 - cosw; b2 = (1 - cosw) / 2;
      a0 = 1 + alpha; a1 = -2 * cosw; a2 = 1 - alpha;
    } else if (mode === "ls") {
      const sq = 2 * Math.sqrt(A) * alpha;
      b0 = A * (A + 1 - (A - 1) * cosw + sq);
      b1 = 2 * A * (A - 1 - (A + 1) * cosw);
      b2 = A * (A + 1 - (A - 1) * cosw - sq);
      a0 = A + 1 + (A - 1) * cosw + sq;
      a1 = -2 * (A - 1 + (A + 1) * cosw);
      a2 = A + 1 + (A - 1) * cosw - sq;
    } else {
      const sq = 2 * Math.sqrt(A) * alpha;
      b0 = A * (A + 1 + (A - 1) * cosw + sq);
      b1 = -2 * A * (A - 1 + (A + 1) * cosw);
      b2 = A * (A + 1 + (A - 1) * cosw - sq);
      a0 = A + 1 - (A - 1) * cosw + sq;
      a1 = 2 * (A - 1 - (A + 1) * cosw);
      a2 = A + 1 - (A - 1) * cosw - sq;
    }
    return { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 };
  };

  const filters = [
    makeBq("hp", hpHz, 0),
    makeBq("ls", 220, lsDb),
    makeBq("hs", 3200, hsDb),
    makeBq("lp", lpHz, 0),
  ];

  const magSq = (bq: Bq, w: number): number => {
    const c1 = Math.cos(w), s1 = Math.sin(w);
    const c2 = Math.cos(2 * w), s2 = Math.sin(2 * w);
    const nr = bq.b0 + bq.b1 * c1 + bq.b2 * c2;
    const ni = -(bq.b1 * s1 + bq.b2 * s2);
    const dr = 1 + bq.a1 * c1 + bq.a2 * c2;
    const di = -(bq.a1 * s1 + bq.a2 * s2);
    return (nr * nr + ni * ni) / Math.max(1e-12, dr * dr + di * di);
  };

  // Plot 20 Hz .. 20 kHz log-spaced, +12 dB .. -24 dB vertical range
  const dbToY = (db: number) => {
    const clamped = Math.max(-24, Math.min(12, db));
    return ((12 - clamped) / 36) * (H - 12) + 6;
  };
  const y0 = dbToY(0);
  const pts: string[] = [];
  const N = 64;
  for (let i = 0; i < N; i++) {
    const u = i / (N - 1);
    const freq = 20 * Math.pow(1000, u);
    const w = (2 * Math.PI * freq) / fs;
    let m2 = 1;
    for (const f of filters) m2 *= magSq(f, w);
    const db = 10 * Math.log10(Math.max(1e-6, m2));
    pts.push(`${(u * W).toFixed(1)},${dbToY(db).toFixed(1)}`);
  }
  const fillPoly = `0,${H} ${pts.join(" ")} ${W},${H}`;
  const gridF = [100, 1000, 10000].map((f) => {
    const x = (Math.log(f / 20) / Math.log(1000)) * W;
    return `<line x1="${x.toFixed(1)}" y1="0" x2="${x.toFixed(1)}" y2="${H}" stroke="rgba(255,255,255,0.06)" stroke-dasharray="3,4" />`;
  }).join("");

  return `
    <svg class="space-ir-svg" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true">
      <defs>
        <linearGradient id="spEqFill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#3ddc97" stop-opacity="0.34" />
          <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.03" />
        </linearGradient>
      </defs>
      ${gridF}
      <line x1="0" y1="${y0.toFixed(1)}" x2="${W}" y2="${y0.toFixed(1)}" stroke="rgba(255,255,255,0.16)" stroke-width="1" />
      <polygon points="${fillPoly}" fill="url(#spEqFill)" />
      <polyline points="${pts.join(" ")}" fill="none" stroke="#3ddc97" stroke-width="2" />
    </svg>
  `;
}

const TAPE_SYNC_DIVS: ReadonlyArray<readonly [string, number]> = [
  ["1/1", 4.0],
  ["1/2 dotted", 3.0],
  ["1/2", 2.0],
  ["1/2 triplet", 4 / 3],
  ["1/4 dotted", 1.5],
  ["1/4", 1.0],
  ["1/4 triplet", 2 / 3],
  ["1/8 dotted", 0.75],
  ["1/8", 0.5],
  ["1/8 triplet", 1 / 3],
  ["1/16 dotted", 0.375],
  ["1/16", 0.25],
  ["1/16 triplet", 1 / 6],
  ["1/32 dotted", 0.1875],
  ["1/32", 0.125],
  ["1/32 triplet", 1 / 12],
  ["1/64 dotted", 0.09375],
  ["1/64", 0.0625],
  ["1/64 triplet", 1 / 24],
];

function pulseTempoLeds(bpm?: number) {
  const beatMs = `${(60000 / Math.max(30, Math.min(260, bpm || state?.rig.tempo_bpm || 120))).toFixed(1)}ms`;
  document.querySelectorAll<HTMLElement>(".tempo-led").forEach((led) => {
    led.style.setProperty("--beat-ms", beatMs);
    led.style.animation = "none";
    void led.offsetWidth;
    led.style.animation = "";
  });
}

function triggerTapTempo() {
  const now = performance.now();
  if (tapTimes.length > 0 && now - tapTimes[tapTimes.length - 1] > 2200) tapTimes = [];
  tapTimes.push(now);
  // Rolling 4-tap window (4-beat quarter-note tap tempo)
  if (tapTimes.length > 4) tapTimes.shift();
  if (tapTimes.length >= 2) {
    const span = tapTimes[tapTimes.length - 1] - tapTimes[0];
    const avg = span / (tapTimes.length - 1);
    const bpm = Math.max(30, Math.min(260, Math.round((60000 / avg) * 10) / 10));
    pulseTempoLeds(bpm);
    apiPost("/api/rigs/tempo", { bpm });
  } else {
    pulseTempoLeds();
  }
}

function formatTapeEchoStatus(block: SlotBlock, bpm: number): { synced: boolean; summary: string } {
  const synced = (block.params?.["5"] ?? 0) >= 0.5;
  const clampedBpm = Math.max(30, Math.min(260, bpm || 120));
  if (synced) {
    const idx = Math.max(
      0,
      Math.min(
        TAPE_SYNC_DIVS.length - 1,
        Math.round((block.params?.["6"] ?? 5 / (TAPE_SYNC_DIVS.length - 1)) * (TAPE_SYNC_DIVS.length - 1)),
      ),
    );
    const [label, beats] = TAPE_SYNC_DIVS[idx];
    const ms = (60000 / clampedBpm) * beats;
    const msStr = ms >= 100 ? `${Math.round(ms)} ms` : `${ms.toFixed(1)} ms`;
    return { synced: true, summary: `${label} @ ${clampedBpm.toFixed(1)} BPM → ${msStr}` };
  }
  const freeMs = 20 + (block.params?.["0"] ?? 0.24) * 1980;
  return { synced: false, summary: `${Math.round(freeMs)} ms (Rig Tempo: ${clampedBpm.toFixed(1)} BPM)` };
}

function updateTapeEchoStatusLive(el: HTMLElement, block: SlotBlock, bpm: number) {
  const info = formatTapeEchoStatus(block, bpm);
  const pill = el.querySelector<HTMLElement>("#tapeSyncPill");
  if (pill) {
    pill.textContent = info.synced ? "Tempo Sync" : "Free Time";
    pill.style.opacity = info.synced ? "1" : "0.75";
  }
  const txt = el.querySelector<HTMLElement>("#tapeSyncReadout");
  if (txt) txt.textContent = info.summary;
  const timeWrap = el.querySelector<HTMLElement>("[data-tape-time-ctrl]");
  if (timeWrap) timeWrap.style.opacity = info.synced ? "0.48" : "1";
}

function findTapTempoBadge(s: FullStateDto): string | null {
  const b = (s.config.midi_bindings || []).find((x) => x.target?.type === "tap_tempo");
  if (!b) return null;
  const t = b.trigger;
  if (t.kind === "cc") return `Ch ${t.channel} CC ${t.controller}`;
  if (t.kind === "note") return `Ch ${t.channel} N${t.note}`;
  if (t.kind === "program_change") return `Ch ${t.channel} PC ${t.program}`;
  return "MIDI";
}

function updateSpaceVisualizerLive(el: HTMLElement, pv: IrPreviewInfo, block: SlotBlock) {
  const pdNorm = block.params?.["2"] ?? 0.06;
  const lenNorm = block.params?.["3"] ?? 1.0;
  const lcNorm = block.params?.["4"] ?? 0.10;
  const hcNorm = block.params?.["5"] ?? 0.42;
  const revOn = (block.params?.["7"] ?? 0) >= 0.5;
  const lsNorm = block.params?.["9"] ?? 12 / 18;
  const hsNorm = block.params?.["10"] ?? 12 / 18;
  const shimNorm = block.params?.["11"] ?? 0;
  const modNorm = block.params?.["12"] ?? 0;
  const modRateNorm = block.params?.["13"] ?? 0.408;

  const host = el.querySelector<HTMLElement>("#spaceIrSvgHost");
  if (host) {
    host.classList.toggle("shimmer-on", shimNorm > 0.01);
    host.innerHTML = renderSpaceIrSvg(pv, pdNorm, lenNorm, revOn);
  }
  const eqHost = el.querySelector<HTMLElement>("#spaceEqSvgHost");
  if (eqHost) {
    eqHost.innerHTML = `<span class="space-eq-label">Wet EQ &amp; Damp</span>${renderSpaceEqSvg(lcNorm, hcNorm, lsNorm, hsNorm, pv.sample_rate)}`;
  }

  const statsEl = el.querySelector<HTMLElement>("#spaceIrLiveStats");
  if (statsEl) {
    const effDur = pv.duration_secs * (0.1 + lenNorm * 0.9);
    const pdMs = Math.round(pdNorm * 250);
    const shimPct = Math.round(shimNorm * 100);
    const modPct = Math.round(modNorm * 100);
    const modRateHz = 0.1 * Math.pow(40, modRateNorm);
    const srLabel =
      pv.source_sample_rate && pv.source_sample_rate !== pv.sample_rate
        ? `${(pv.source_sample_rate / 1000).toFixed(1)}→${(pv.sample_rate / 1000).toFixed(0)} kHz`
        : `${(pv.sample_rate / 1000).toFixed(0)} kHz`;
    const chLabel = pv.channels >= 4 ? "4ch Stereo" : pv.channels === 2 ? "Stereo" : "Mono";
    statsEl.textContent = `${effDur.toFixed(2)} s · Pre ${pdMs} ms · ${chLabel} · ${srLabel}${revOn ? " · REV" : ""}${shimPct > 0 ? ` · Shimmer ${shimPct}%` : ""}${modPct > 0 ? ` · Mod ${modPct}% (${modRateHz.toFixed(2)} Hz)` : ""}`;
  }
  const rulerEl = el.querySelector<HTMLElement>("#spaceIrRuler");
  if (rulerEl) {
    const totalAxis = pv.duration_secs + pdNorm * 0.25;
    rulerEl.innerHTML = `<span>0.0s</span><span>${(totalAxis * 0.25).toFixed(2)}s</span><span>${(totalAxis * 0.5).toFixed(2)}s</span><span>${(totalAxis * 0.75).toFixed(2)}s</span><span>${totalAxis.toFixed(2)}s</span>`;
  }
}

function setOpenPop(next: typeof openPop) {
  const wasCpu = openPop === "cpu";
  const isCpu = next === "cpu";
  openPop = next;
  if (isCpu) {
    lastCpuUiUpdateMs = 0;
  }
  if (next === "meters") {
    lastMeterTextUpdateMs = 0;
  }
  if (wasCpu !== isCpu) {
    apiPost("/api/audio/cpu-profiler", { active: isCpu }).catch(() => {});
  }
}

async function stepSlotCapture(slot: number, kind: CaptureKind, currentPath: string | null, delta: -1 | 1) {
  let cached = captureListCache[kind];
  if (!cached || Date.now() - cached.ts > 30_000) {
    try {
      const res = await getIrFiles(kind);
      const files =
        kind === "reverb"
          ? res.files || []
          : (res.files || []).filter((f) => f.kind === kind);
      cached = { ts: Date.now(), files };
      captureListCache[kind] = cached;
    } catch {
      return;
    }
  }
  const all = cached.files;
  if (all.length === 0) {
    showToast(kind === "reverb" ? "No reverb IR files found in your library yet" : `No .${kind} files found in your library yet`, false);
    return;
  }

  // Prefer stepping within the current file's folder if it has multiple captures; otherwise step across all files.
  let pool = all;
  let scopeLabel = "library";
  if (currentPath) {
    const cur = all.find((f) => f.path === currentPath);
    if (cur) {
      const siblings = all.filter(
        (f) => (f.root_id || "") === (cur.root_id || "") && (f.rel_dir || "") === (cur.rel_dir || ""),
      );
      if (siblings.length >= 2) {
        pool = siblings;
        scopeLabel = cur.folder || cur.root_label || "folder";
      }
    }
  }

  const curIdx = currentPath ? pool.findIndex((f) => f.path === currentPath) : -1;
  const nextIdx =
    curIdx < 0
      ? delta > 0
        ? 0
        : pool.length - 1
      : (curIdx + delta + pool.length) % pool.length;
  const next = pool[nextIdx];
  if (!next) return;
  await apiPost("/api/chain/slot/file", { slot, path: next.path });
  showToast(`${next.name} (${nextIdx + 1}/${pool.length} · ${scopeLabel})`, true);
}

const app = document.getElementById("app") as HTMLElement;

function effectiveCtrlMode(): "knobs" | "sliders" {
  if (ctrlMode === "auto") return window.innerWidth < 680 ? "sliders" : "knobs";
  return ctrlMode;
}

function applyTheme(theme: string) {
  if (theme === "dark") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", theme);
}

function dbToMeterPct(db: number): number {
  if (!Number.isFinite(db)) return 0;
  return Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
}

function paintMeterFill(fillId: string, rmsDb: number) {
  const pct = dbToMeterPct(rmsDb);
  // Quantize to 0.5% steps and skip DOM write when unchanged (zero repaints when silent/steady)
  const maskScale = (Math.round((100 - pct) * 2) / 200).toFixed(3);
  if (lastPaintedMask.get(fillId) === maskScale) return;
  const fill = document.getElementById(fillId);
  if (fill) {
    lastPaintedMask.set(fillId, maskScale);
    fill.style.transform = `scaleX(${maskScale})`;
  }
}

function paintBarAndPeak(fillId: string, peakId: string, rmsDb: number, holdDb: number) {
  paintMeterFill(fillId, rmsDb);
  const pct = dbToMeterPct(holdDb);
  const key = pct <= 0.4 ? "0" : `${(Math.round(pct * 2) / 2).toFixed(1)}:${holdDb >= CLIP_THRESHOLD_DB ? 2 : holdDb >= -12 ? 1 : 0}`;
  if (lastPaintedPeak.get(peakId) === key) return;
  const peak = document.getElementById(peakId);
  if (peak) {
    lastPaintedPeak.set(peakId, key);
    if (pct <= 0.4) {
      peak.style.opacity = "0";
    } else {
      peak.style.opacity = "1";
      peak.style.left = `calc(${(Math.round(pct * 2) / 2).toFixed(1)}% - 1.5px)`;
      peak.classList.toggle("hot", holdDb >= -12 && holdDb < CLIP_THRESHOLD_DB);
      peak.classList.toggle("clip", holdDb >= CLIP_THRESHOLD_DB);
    }
  }
}

function syncMetersDom(t: TelemetryFrame, forceText = false) {
  if (!isMetersShown()) return;
  const now = performance.now();
  const inLRms = t.input_l_rms_db ?? t.input_rms_db;
  const inRRms = t.input_r_rms_db ?? t.input_rms_db;
  const inLPeak = t.input_l_peak_db ?? t.input_peak_db;
  const inRPeak = t.input_r_peak_db ?? t.input_peak_db;
  const outLRms = t.output_l_rms_db ?? t.output_rms_db;
  const outRRms = t.output_r_rms_db ?? t.output_rms_db;
  const outLPeak = t.output_l_peak_db ?? t.output_peak_db;
  const outRPeak = t.output_r_peak_db ?? t.output_peak_db;

  if (!forceText) {
    updateMeterChannel(meterState.in, t.input_peak_db, now);
    updateMeterChannel(meterState.out, t.output_peak_db, now);
    updateMeterChannel(meterState.inL, inLPeak, now);
    updateMeterChannel(meterState.inR, inRPeak, now);
    updateMeterChannel(meterState.outL, outLPeak, now);
    updateMeterChannel(meterState.outR, outRPeak, now);
  }

  // Per-slot mini IN/OUT meters inside the block editor header
  let slotMeter: { in_rms_db: number; in_peak_db: number; out_rms_db: number; out_peak_db: number } | null = null;
  if (selected.kind === "slot") {
    if (selected.slot !== lastMeterSlotIdx) {
      lastMeterSlotIdx = selected.slot;
      meterState.slotIn = makeMeterChannel();
      meterState.slotOut = makeMeterChannel();
    }
    const sm = t.slot_meters?.[selected.slot];
    if (sm) {
      slotMeter = sm;
      if (!forceText) {
        updateMeterChannel(meterState.slotIn, sm.in_peak_db, now);
        updateMeterChannel(meterState.slotOut, sm.out_peak_db, now);
      }
      paintBarAndPeak("slotMeterIn", "slotMeterInPeak", sm.in_rms_db, meterState.slotIn.holdDb);
      paintBarAndPeak("slotMeterOut", "slotMeterOutPeak", sm.out_rms_db, meterState.slotOut.holdDb);
      document.getElementById("slotClipInLed")?.classList.toggle("lit", meterState.slotIn.clipped);
      document.getElementById("slotClipOutLed")?.classList.toggle("lit", meterState.slotOut.clipped);
    }
  }

  // Option 1: Toolbar strip
  paintBarAndPeak("meterIn", "meterInPeak", t.input_rms_db, meterState.in.holdDb);
  paintBarAndPeak("meterOut", "meterOutPeak", t.output_rms_db, meterState.out.holdDb);
  document.getElementById("clipInLed")?.classList.toggle("lit", meterState.in.clipped);
  document.getElementById("clipOutLed")?.classList.toggle("lit", meterState.out.clipped);
  const gateLed = document.getElementById("gateLed");
  if (gateLed) gateLed.classList.toggle("open", t.gate_open);

  // Option 3: Stereo Gain-Staging Popover bars & clips
  if (openPop === "meters") {
    paintBarAndPeak("mpInL", "mpInLPeak", inLRms, meterState.inL.holdDb);
    paintBarAndPeak("mpInR", "mpInRPeak", inRRms, meterState.inR.holdDb);
    paintBarAndPeak("mpOutL", "mpOutLPeak", outLRms, meterState.outL.holdDb);
    paintBarAndPeak("mpOutR", "mpOutRPeak", outRRms, meterState.outR.holdDb);
    document.getElementById("mpInLClip")?.classList.toggle("lit", meterState.inL.clipped);
    document.getElementById("mpInRClip")?.classList.toggle("lit", meterState.inR.clipped);
    document.getElementById("mpOutLClip")?.classList.toggle("lit", meterState.outL.clipped);
    document.getElementById("mpOutRClip")?.classList.toggle("lit", meterState.outR.clipped);
  }

  // Option 2: IN / OUT inspector panel calibrated studio meters
  if (selected.kind === "in") {
    paintBarAndPeak("ioInL", "ioInLPeak", inLRms, meterState.inL.holdDb);
    paintBarAndPeak("ioInR", "ioInRPeak", inRRms, meterState.inR.holdDb);
    document.getElementById("ioInClip")?.classList.toggle("lit", meterState.in.clipped);
    const badge = document.getElementById("ioInGateBadge");
    if (badge) {
      const gateEnabled = state?.rig.input.gate_enabled ?? true;
      badge.textContent = !gateEnabled ? "GATE OFF" : t.gate_open ? "GATE OPEN" : "GATE CLOSED";
      badge.className = `io-status-pill ${!gateEnabled ? "off" : t.gate_open ? "open" : "closed"}`;
    }
  } else if (selected.kind === "out") {
    paintBarAndPeak("ioOutL", "ioOutLPeak", outLRms, meterState.outL.holdDb);
    paintBarAndPeak("ioOutR", "ioOutRPeak", outRRms, meterState.outR.holdDb);
    document.getElementById("ioOutClip")?.classList.toggle("lit", meterState.out.clipped);
  }

  // Throttled numeric dB text (~160 ms) to keep numbers legible and jitter-free
  if (forceText || now - lastMeterTextUpdateMs >= METER_TEXT_REFRESH_MS) {
    lastMeterTextUpdateMs = now;
    const inDbEl = document.getElementById("meterInDb");
    if (inDbEl) {
      inDbEl.textContent = formatDbShort(meterState.in.holdDb);
      inDbEl.classList.toggle("hot", meterState.in.holdDb >= -12 && !meterState.in.clipped);
      inDbEl.classList.toggle("clip", meterState.in.clipped);
    }
    const outDbEl = document.getElementById("meterOutDb");
    if (outDbEl) {
      outDbEl.textContent = formatDbShort(meterState.out.holdDb);
      outDbEl.classList.toggle("hot", meterState.out.holdDb >= -12 && !meterState.out.clipped);
      outDbEl.classList.toggle("clip", meterState.out.clipped);
    }

    const headroomDb = meterState.out.holdDb <= -59.5 ? null : Math.max(0, -meterState.out.holdDb);
    const headroomClass =
      headroomDb === null ? "" : headroomDb < 1.5 ? "crit" : headroomDb < 6 ? "warn" : "ok";

    if (openPop === "meters") {
      const setTxt = (id: string, txt: string) => {
        const el = document.getElementById(id);
        if (el) el.textContent = txt;
      };
      setTxt("mpInLDb", formatDbShort(meterState.inL.holdDb));
      setTxt("mpInRDb", formatDbShort(meterState.inR.holdDb));
      setTxt("mpOutLDb", formatDbShort(meterState.outL.holdDb));
      setTxt("mpOutRDb", formatDbShort(meterState.outR.holdDb));
      setTxt("mpInMax", `Max ${formatDbShort(meterState.in.maxDb)} dB`);
      setTxt("mpOutMax", `Max ${formatDbShort(meterState.out.maxDb)} dB`);

      const netEl = document.getElementById("mpNetGain");
      if (netEl) {
        if (t.input_rms_db > -55 && t.output_rms_db > -55) {
          netEl.textContent = formatSignedDb(t.output_rms_db - t.input_rms_db);
        } else {
          netEl.textContent = "—";
        }
      }
      const hrEl = document.getElementById("mpHeadroom");
      if (hrEl) {
        hrEl.textContent = headroomDb === null ? "—" : `${headroomDb.toFixed(1)} dB`;
        hrEl.className = `meter-stat-val ${headroomClass}`;
      }
      const gateEl = document.getElementById("mpGateState");
      if (gateEl) {
        const gateEnabled = state?.rig.input.gate_enabled ?? true;
        gateEl.textContent = !gateEnabled ? "BYPASSED" : t.gate_open ? "OPEN" : "CLOSED";
        gateEl.className = `meter-stat-val ${!gateEnabled ? "" : t.gate_open ? "ok" : "warn"}`;
      }
    }

    if (selected.kind === "in") {
      const setTxt = (id: string, txt: string) => {
        const el = document.getElementById(id);
        if (el) el.textContent = txt;
      };
      setTxt("ioInLDb", formatDbShort(meterState.inL.holdDb));
      setTxt("ioInRDb", formatDbShort(meterState.inR.holdDb));
      setTxt("ioInPeakDb", `${formatDbShort(meterState.in.holdDb)} dB`);
      setTxt("ioInMaxDb", `${formatDbShort(meterState.in.maxDb)} dB`);
    } else if (selected.kind === "out") {
      const setTxt = (id: string, txt: string) => {
        const el = document.getElementById(id);
        if (el) el.textContent = txt;
      };
      setTxt("ioOutLDb", formatDbShort(meterState.outL.holdDb));
      setTxt("ioOutRDb", formatDbShort(meterState.outR.holdDb));
      setTxt("ioOutPeakDb", `${formatDbShort(meterState.out.holdDb)} dB`);
      setTxt("ioOutMaxDb", `${formatDbShort(meterState.out.maxDb)} dB`);
      const hrEl = document.getElementById("ioOutHeadroom");
      if (hrEl) {
        hrEl.textContent = headroomDb === null ? "Headroom —" : `Headroom ${headroomDb.toFixed(1)} dB`;
        hrEl.className = `io-status-pill ${headroomClass}`;
      }
    } else if (selected.kind === "slot" && slotMeter) {
      const sInEl = document.getElementById("slotMeterInDb");
      if (sInEl) {
        sInEl.textContent = formatDbShort(meterState.slotIn.holdDb);
        sInEl.classList.toggle("hot", meterState.slotIn.holdDb >= -12 && !meterState.slotIn.clipped);
        sInEl.classList.toggle("clip", meterState.slotIn.clipped);
      }
      const sOutEl = document.getElementById("slotMeterOutDb");
      if (sOutEl) {
        sOutEl.textContent = formatDbShort(meterState.slotOut.holdDb);
        sOutEl.classList.toggle("hot", meterState.slotOut.holdDb >= -12 && !meterState.slotOut.clipped);
        sOutEl.classList.toggle("clip", meterState.slotOut.clipped);
      }
      const deltaEl = document.getElementById("slotMeterDelta");
      if (deltaEl) {
        if (slotMeter.in_rms_db > -55 && slotMeter.out_rms_db > -55) {
          const d = slotMeter.out_rms_db - slotMeter.in_rms_db;
          deltaEl.textContent = `${d >= 0 ? "+" : ""}${d.toFixed(1)}`;
          deltaEl.classList.toggle("boost", d >= 1.5);
          deltaEl.classList.toggle("cut", d <= -1.5);
        } else {
          deltaEl.textContent = "→";
          deltaEl.classList.remove("boost", "cut");
        }
      }
    }
  }
}

function updateTelemetryDom(t: TelemetryFrame) {
  lastTelemetry = t;
  syncMetersDom(t, false);
  const cpuEl = document.getElementById("cpuStat");
  const connText = document.getElementById("connText");
  const now = performance.now();
  if (now - lastCpuUiUpdateMs >= CPU_UI_REFRESH_MS) {
    lastCpuUiUpdateMs = now;
    const xr = t.xruns > 0 ? ` · ⚠ ${t.xruns}` : "";
    lastCpuStatText = `${t.cpu_percent.toFixed(1)}% CPU · ${t.latency_ms.toFixed(1)} ms${xr}`;
    if (cpuEl) {
      cpuEl.textContent = lastCpuStatText;
    }
    if (openPop === "cpu") {
      updateCpuProfilerDom(t);
    }
  }
  if (connText) {
    connText.textContent = t.audio_running
      ? `Live · ${(t.sample_rate / 1000).toFixed(1)}k/${t.buffer_size}`
      : "Audio Idle";
  }
  tuner.update(t.tuner);
}

function updateCpuProfilerDom(t: TelemetryFrame) {
  const body = document.getElementById("cpuPopBody");
  const meta = document.getElementById("cpuPopMeta");
  if (!body || !state) return;
  const budgetMs = t.sample_rate > 0 ? (t.buffer_size / t.sample_rate) * 1000 : 0;
  if (meta) {
    meta.textContent = t.audio_running
      ? `1 RT Core · ${(t.sample_rate / 1000).toFixed(1)} kHz · ${t.buffer_size} smp · ${budgetMs.toFixed(2)} ms budget`
      : "Audio engine idle";
  }
  const slotPcts = t.slot_cpu_pct || [];
  const rig = state.rig;
  let slotsSum = 0;
  const rows: { label: string; pct: number; color: string; bypassed?: boolean }[] = [];
  for (let i = 0; i < rig.slots.length; i++) {
    const blk = rig.slots[i];
    if (!blk) continue;
    const pct = slotPcts[i] ?? 0;
    slotsSum += pct;
    rows.push({
      label: `#${i + 1} ${blk.name}`,
      pct,
      color: blockAccentColor(blk.plugin_uid, blk.category),
      bypassed: !blk.enabled,
    });
  }
  const overhead = Math.max(0, t.cpu_percent - slotsSum);
  rows.push({ label: "IO / Gate / Global EQ / Overhead", pct: overhead, color: "#64748b" });

  const toUs = (pct: number) => Math.round((pct / 100) * budgetMs * 1000);
  const xruns = t.xruns || 0;
  const dspOv = t.dsp_overruns || 0;
  const lockSk = t.lock_skips || 0;
  const ringUn = t.ring_underruns || 0;
  const healthHtml =
    xruns === 0
      ? `<div class="cpu-prof-total" style="margin-top:2px;font-size:11px">
           <span style="color:var(--muted)">Audio Health</span>
           <span style="color:#3ddc97;font-weight:600">0 glitches</span>
         </div>`
      : `<div class="cpu-prof-total" style="margin-top:2px;font-size:11px;align-items:center;gap:6px">
           <span style="color:#f59e0b;font-weight:600">⚠ ${xruns} glitch${xruns === 1 ? "" : "es"} <span style="color:var(--muted);font-weight:400">(DSP ${dspOv} · Lock ${lockSk} · Ring ${ringUn})</span></span>
           <button type="button" class="btn" id="resetXrunsBtn" style="padding:2px 7px;font-size:10px">Reset</button>
         </div>`;

  body.innerHTML =
    rows
      .map((r) => {
        const w = Math.max(0, Math.min(100, r.pct));
        return `<div class="cpu-prof-row ${r.bypassed ? "dim" : ""}">
          <div class="cpu-prof-top">
            <span class="cpu-prof-name" title="${escapeHtml(r.label)}">${escapeHtml(r.label)}${r.bypassed ? " (bypass)" : ""}</span>
            <span class="cpu-prof-val">${r.pct.toFixed(1)}% · ${toUs(r.pct)} µs</span>
          </div>
          <div class="cpu-prof-track"><div class="cpu-prof-fill" style="width:${w.toFixed(1)}%;background:${r.color}"></div></div>
        </div>`;
      })
      .join("") +
    `<div class="cpu-prof-total">
       <span>Total DSP Load</span>
       <strong>${t.cpu_percent.toFixed(1)}% · ${toUs(t.cpu_percent)} µs / ${Math.round(budgetMs * 1000)} µs</strong>
     </div>` +
    healthHtml;

  body.querySelector("#resetXrunsBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    lastCpuUiUpdateMs = 0;
    apiPost("/api/audio/xruns/reset", {}).catch(() => {});
  });
}

async function refresh() {
  try {
    const next = await getState();
    state = next;
    applyTheme(next.config.theme || "dark");
    // Ensure selected slot points to a valid block if initial slot is empty
    if (selected.kind === "slot" && !next.rig.slots[selected.slot]) {
      const firstPop = next.rig.slots.findIndex((s) => s !== null);
      if (firstPop >= 0) selected = { kind: "slot", slot: firstPop };
    }
    render();
  } catch (e) {
    app.innerHTML = `<div class="empty-cta" style="margin-top:80px">
      <h2>Connecting to RigFoundry Engine…</h2>
      <div style="font-size:13px">${escapeHtml(String(e))}</div>
      <button type="button" class="btn primary" onclick="location.reload()">Retry</button>
    </div>`;
  }
}

let pendingRefresh = false;
let suppressEchoUntil = 0;
let echoSyncTimer: number | null = null;

function scheduleSyncWhenIdle(delayMs = 260) {
  if (echoSyncTimer) window.clearTimeout(echoSyncTimer);
  echoSyncTimer = window.setTimeout(() => {
    echoSyncTimer = null;
    if (pendingRefresh && !isAnyControlDragging()) {
      pendingRefresh = false;
      refresh();
    }
  }, delayMs);
}

onAllDragsEnded(() => {
  if (pendingRefresh) {
    scheduleSyncWhenIdle(70);
  }
});

// True leading+trailing throttle so audio reacts continuously while dragging (never debounced!)
function makeThrottle<T extends unknown[]>(fn: (...args: T) => void, intervalMs: number) {
  let lastRun = 0;
  let timer: number | null = null;
  let latestArgs: T | null = null;

  return (...args: T) => {
    const now = performance.now();
    suppressEchoUntil = now + 220;
    latestArgs = args;
    const remaining = intervalMs - (now - lastRun);
    if (remaining <= 0) {
      if (timer) {
        window.clearTimeout(timer);
        timer = null;
      }
      lastRun = now;
      fn(...args);
      latestArgs = null;
    } else if (!timer) {
      timer = window.setTimeout(() => {
        timer = null;
        lastRun = performance.now();
        if (latestArgs) {
          const a = latestArgs;
          latestArgs = null;
          suppressEchoUntil = lastRun + 220;
          fn(...a);
        }
      }, remaining);
    }
  };
}

const sendParamNow = makeThrottle((slot: number, param_index: number, value: number) => {
  apiPost<{ ok: boolean; display_value?: string | null }>("/api/chain/slot/param", { slot, param_index, value })
    .then((res) => {
      if (!res || !isRichDisplayString(res.display_value)) return;
      const disp = res.display_value!;
      const rt = state?.slot_runtimes[slot];
      const pd = rt?.params.find((p) => p.index === param_index);
      if (pd) pd.display_value = disp;
      const el = document.querySelector<KnobElement>(
        `[data-param-slot="${slot}"][data-param-index="${param_index}"]`,
      );
      el?.setExternalDisplay?.(disp);
    })
    .catch(() => {});
}, 25);

function sendParamThrottled(slot: number, param_index: number, value: number) {
  if (state?.rig.slots[slot]) {
    state.rig.slots[slot]!.params[String(param_index)] = value;
  }
  sendParamNow(slot, param_index, value);
}

const sendStripThrottled = makeThrottle((slot: number, strip: SlotBlock["strip"]) => {
  if (state?.rig.slots[slot]) {
    state.rig.slots[slot]!.strip = { ...strip };
  }
  apiPost("/api/chain/slot/strip", { slot, strip }).catch(() => {});
}, 25);

const sendIoThrottled = makeThrottle((endpoint: string, payload: unknown) => {
  apiPost(endpoint, payload).catch(() => {});
}, 25);

let activeSlotCtxMenu: HTMLElement | null = null;
function closeSlotContextMenu() {
  if (activeSlotCtxMenu) {
    activeSlotCtxMenu.remove();
    activeSlotCtxMenu = null;
  }
}

function openSlotContextMenu(slot: number, anchorEl: HTMLElement) {
  closeSlotContextMenu();
  if (!state) return;
  const s = state;
  const rig = s.rig;
  if (slot < 0 || slot >= rig.slots.length) return;
  const block = rig.slots[slot];
  const rt = s.slot_runtimes[slot];
  const canAddSlot = rig.slots.length < 32;
  const canDeleteSlot = rig.slots.length > 1;
  const inSplit = isSlotInsideSplit(rig, slot);
  const isRouting = !!block && (block.plugin_uid === "builtin:split" || block.plugin_uid === "builtin:mix");
  const laneArg = inSplit && block && !isRouting ? block.lane : undefined;

  const menu = document.createElement("div");
  menu.className = "slot-ctx-menu";
  menu.id = "slotCtxMenu";
  menu.setAttribute("role", "menu");

  const clipUid = s.clipboard_plugin_uid || null;
  const clipName = s.clipboard_plugin_name || null;
  const sameAsClip = !!block && !!clipUid && block.plugin_uid === clipUid;
  const blockPresets = s.block_presets || [];
  const matchingPresetCount = block && !isRouting
    ? blockPresets.filter((p) => p.plugin_uid === block.plugin_uid).length
    : 0;

  if (block) {
    const dispName = slotDisplayName(block);
    menu.innerHTML = `
      <div class="slot-ctx-head">
        <span class="slot-ctx-title">${escapeHtml(dispName)}</span>
        <span class="slot-ctx-sub">Slot ${slot + 1}${inSplit ? ` · Path ${block.lane === 1 ? "B" : "A"}` : ""}</span>
      </div>
      <button type="button" class="slot-ctx-item" data-act="toggle">
        <span class="slot-ctx-ic">${block.enabled ? "●" : "○"}</span>${block.enabled ? "Bypass" : "Enable"}
      </button>
      ${
        !isRouting
          ? `<button type="button" class="slot-ctx-item" data-act="rename-slot" title="Customize label, icon &amp; color on this slot (e.g. OD, Morning Glory)">
              <span class="slot-ctx-ic">✎</span>Rename / Icon…
            </button>`
          : ""
      }
      <div class="slot-ctx-row">
        <button type="button" class="slot-ctx-item compact" data-act="ins-before" ${canAddSlot ? "" : "disabled"} title="Insert empty slot before Slot ${slot + 1}">+ Before</button>
        <button type="button" class="slot-ctx-item compact" data-act="ins-after" ${canAddSlot ? "" : "disabled"} title="Insert empty slot after Slot ${slot + 1}">+ After</button>
      </div>
      <div class="slot-ctx-row">
        <button type="button" class="slot-ctx-item compact" data-act="move-left" ${slot === 0 ? "disabled" : ""}>‹ Move Left</button>
        <button type="button" class="slot-ctx-item compact" data-act="move-right" ${slot >= rig.slots.length - 1 ? "disabled" : ""}>Move Right ›</button>
      </div>
      ${
        inSplit && !isRouting
          ? `<button type="button" class="slot-ctx-item" data-act="switch-lane">
              <span class="slot-ctx-ic">⇄</span>Move to Path ${block.lane === 0 ? "B" : "A"}
            </button>`
          : ""
      }
      ${
        rt?.has_gui
          ? `<button type="button" class="slot-ctx-item" data-act="open-gui">
              <span class="slot-ctx-ic">◫</span>Open Plugin UI
            </button>`
          : ""
      }
      ${
        !isRouting
          ? (() => {
              const assignedFs = s.rig.footswitches.find((f) => f.mode === "stomp" && f.target_slot === slot);
              if (assignedFs) {
                return `<div class="slot-ctx-row">
                  <button type="button" class="slot-ctx-item compact" data-act="midi-learn-fs" title="Press a MIDI controller switch to re-assign FS ${assignedFs.index + 1}">M Re-learn FS ${assignedFs.index + 1}</button>
                  <button type="button" class="slot-ctx-item compact danger" data-act="unassign-fs" title="Remove FS ${assignedFs.index + 1} assignment from this slot">✕ Unassign FS ${assignedFs.index + 1}</button>
                </div>`;
              }
              return `<button type="button" class="slot-ctx-item" data-act="midi-learn-fs" title="Assign an available footswitch (auto-expands up to 16) and MIDI Learn bypass">
                <span class="slot-ctx-ic">M</span>MIDI Learn Footswitch…
              </button>`;
            })()
          : ""
      }
      ${
        !isRouting
          ? `<div class="slot-ctx-row">
              <button type="button" class="slot-ctx-item compact" data-act="copy" title="Copy plugin and live settings (⌘/Ctrl+C)">⎘ Copy</button>
              <button type="button" class="slot-ctx-item compact" data-act="duplicate" ${canAddSlot ? "" : "disabled"} title="Clone this plugin and its settings into the next slot (⌘/Ctrl+D)">⧉ Duplicate</button>
            </div>`
          : ""
      }
      ${
        clipName && !isRouting
          ? `<button type="button" class="slot-ctx-item primary" data-act="paste" title="${sameAsClip ? `Apply copied ${escapeHtml(clipName)} settings in-place (⌘/Ctrl+V)` : `Replace this slot with copied ${escapeHtml(clipName)} (⌘/Ctrl+V)`}">
              <span class="slot-ctx-ic">⎗</span><span class="slot-ctx-trunc">${sameAsClip ? `Paste Settings (${escapeHtml(clipName)})` : `Paste ${escapeHtml(clipName)}`}</span>
            </button>
            <button type="button" class="slot-ctx-item" data-act="paste-after" ${canAddSlot ? "" : "disabled"} title="Insert copied ${escapeHtml(clipName)} after Slot ${slot + 1} (⌘/Ctrl+Shift+V)">
              <span class="slot-ctx-ic">↳</span><span class="slot-ctx-trunc">Paste After (${escapeHtml(clipName)})</span>
            </button>`
          : ""
      }
      ${
        !isRouting
          ? `<div class="slot-ctx-row">
              <button type="button" class="slot-ctx-item compact" data-act="save-preset" title="Save this block's settings as a global reusable preset">★ Save Preset</button>
              <button type="button" class="slot-ctx-item compact" data-act="load-preset" title="Browse &amp; load saved global block presets">★ Presets${blockPresets.length > 0 ? ` (${matchingPresetCount > 0 ? matchingPresetCount : blockPresets.length})` : ""}</button>
            </div>`
          : ""
      }
      <button type="button" class="slot-ctx-item" data-act="change">
        <span class="slot-ctx-ic">↻</span>Change Plugin…
      </button>
      <div class="slot-ctx-sep"></div>
      <button type="button" class="slot-ctx-item danger" data-act="clear">
        <span class="slot-ctx-ic">✕</span>Clear Plugin
      </button>
      ${
        canDeleteSlot
          ? `<button type="button" class="slot-ctx-item danger" data-act="delete">
              <span class="slot-ctx-ic">🗑</span>Remove Slot
            </button>`
          : ""
      }
    `;
  } else {
    menu.innerHTML = `
      <div class="slot-ctx-head">
        <span class="slot-ctx-title">Empty Slot</span>
        <span class="slot-ctx-sub">Slot ${slot + 1}</span>
      </div>
      <button type="button" class="slot-ctx-item primary" data-act="add-plugin">
        <span class="slot-ctx-ic">+</span>Add Plugin…
      </button>
      ${
        clipName
          ? `<button type="button" class="slot-ctx-item" data-act="paste" title="Paste copied ${escapeHtml(clipName)} and its settings into Slot ${slot + 1} (⌘/Ctrl+V)">
              <span class="slot-ctx-ic">⎗</span><span class="slot-ctx-trunc">Paste ${escapeHtml(clipName)}</span>
            </button>`
          : ""
      }
      ${
        blockPresets.length > 0
          ? `<button type="button" class="slot-ctx-item" data-act="load-preset" title="Load a saved global block preset into Slot ${slot + 1}">
              <span class="slot-ctx-ic">★</span>Load Block Preset (${blockPresets.length})…
            </button>`
          : ""
      }
      <div class="slot-ctx-row">
        <button type="button" class="slot-ctx-item compact" data-act="ins-before" ${canAddSlot ? "" : "disabled"}>+ Before</button>
        <button type="button" class="slot-ctx-item compact" data-act="ins-after" ${canAddSlot ? "" : "disabled"}>+ After</button>
      </div>
      ${
        canDeleteSlot
          ? `<div class="slot-ctx-sep"></div>
            <button type="button" class="slot-ctx-item danger" data-act="delete">
              <span class="slot-ctx-ic">🗑</span>Remove Slot
            </button>`
          : ""
      }
    `;
  }

  menu.addEventListener("pointerdown", (e) => e.stopPropagation());
  menu.addEventListener("click", (e) => {
    e.stopPropagation();
    const btn = (e.target as HTMLElement).closest<HTMLButtonElement>("[data-act]");
    if (!btn || btn.disabled) return;
    const act = btn.dataset.act;
    closeSlotContextMenu();
    selected = { kind: "slot", slot };
    if (act === "toggle" && block) {
      block.enabled = !block.enabled;
      render();
      apiPost("/api/chain/slot/bypass", { slot, enabled: block.enabled });
    } else if (act === "rename-slot" && block) {
      promptRenameSlot(slot, block);
    } else if (act === "ins-before") {
      insertSlotAt(slot, laneArg, true);
    } else if (act === "ins-after") {
      insertSlotAt(slot + 1, laneArg, false);
    } else if (act === "move-left" && slot > 0) {
      selected = { kind: "slot", slot: slot - 1 };
      apiPost("/api/chain/slot/move", { from: slot, to: slot - 1, insert: true });
    } else if (act === "move-right" && slot < rig.slots.length - 1) {
      selected = { kind: "slot", slot: slot + 1 };
      apiPost("/api/chain/slot/move", { from: slot, to: slot + 2, insert: true });
    } else if (act === "switch-lane" && block) {
      apiPost("/api/chain/slot/move", { from: slot, to: slot, lane: block.lane === 0 ? 1 : 0 });
    } else if (act === "copy" && block) {
      apiPost<{ ok: boolean; name: string }>("/api/chain/slot/copy", { slot })
        .then((res) => showToast(`Copied ${res.name} (paste into any slot or rig)`, true))
        .catch(() => {});
    } else if (act === "paste" || act === "paste-after") {
      const insertAfter = act === "paste-after";
      apiPost<{ ok: boolean; slot: number; name: string; mode: string }>("/api/chain/slot/paste", {
        slot,
        insert_after: insertAfter,
      })
        .then((res) => {
          selected = { kind: "slot", slot: res.slot };
          const verb =
            res.mode === "settings"
              ? `Pasted settings to ${res.name}`
              : res.mode === "insert"
                ? `Pasted ${res.name} to Slot ${res.slot + 1}`
                : `Pasted ${res.name} into Slot ${res.slot + 1}`;
          showToast(verb, true);
        })
        .catch(() => {});
    } else if (act === "save-preset" && block) {
      promptSaveBlockPreset(slot, block);
    } else if (act === "load-preset") {
      openBlockPresetsForSlot(slot);
    } else if (act === "duplicate" && block) {
      apiPost<{ ok: boolean; slot: number }>("/api/chain/slot/duplicate", { slot })
        .then((res) => {
          selected = { kind: "slot", slot: res.slot };
          showToast(`Duplicated ${block.name} to Slot ${res.slot + 1}`, true);
        })
        .catch(() => {});
    } else if (act === "open-gui") {
      apiPost("/api/chain/slot/gui", { slot });
    } else if (act === "midi-learn-fs" && block) {
      startQuickSlotMidiLearn(slot);
    } else if (act === "unassign-fs" && block) {
      const nextFs = s.rig.footswitches.map((f) =>
        f.mode === "stomp" && f.target_slot === slot
          ? { ...f, mode: "none" as const, target_slot: null, label: `FS ${f.index + 1}` }
          : f,
      );
      apiPost("/api/footswitches/save", { footswitches: nextFs })
        .then(() => showToast(`Unassigned footswitch from ${block.name}`, true))
        .catch(() => {});
    } else if (act === "change" || act === "add-plugin") {
      openPluginPicker(slot, () => refresh(), block?.lane ?? 0, s.config.recent_plugins || [], {
        onDeleteSlot: canDeleteSlot ? () => deleteSlot(slot) : undefined,
      });
    } else if (act === "clear") {
      apiPost("/api/chain/slot/remove", { slot });
    } else if (act === "delete") {
      deleteSlot(slot);
    }
  });

  document.body.appendChild(menu);
  activeSlotCtxMenu = menu;

  // Position cleanly centered directly ABOVE the plugin slot (flip below only if near top edge)
  const rect = anchorEl.getBoundingClientRect();
  const mw = menu.offsetWidth || 216;
  const mh = menu.offsetHeight || 220;
  let left = rect.left + rect.width / 2 - mw / 2;
  left = Math.max(8, Math.min(window.innerWidth - mw - 8, left));
  let top = rect.top - mh - 10;
  if (top < 8) {
    top = Math.min(window.innerHeight - mh - 8, rect.bottom + 10);
    menu.classList.add("below");
  }
  menu.style.left = `${Math.round(left)}px`;
  menu.style.top = `${Math.round(top)}px`;
}

function startQuickSlotMidiLearn(slot: number) {
  if (!state) return;
  const cur = state.midi_learn_target;
  if (cur && cur.type === "quick_slot_footswitch" && cur.slot === slot) {
    apiPost("/api/midi/learn/cancel", {})
      .then(() => showToast("MIDI Learn cancelled", true))
      .catch(() => {});
    return;
  }
  const blk = state.rig.slots[slot];
  if (!blk || blk.plugin_uid === "builtin:split" || blk.plugin_uid === "builtin:mix") return;
  apiPost("/api/midi/learn/start", { target: { type: "quick_slot_footswitch", slot } })
    .then(() =>
      showToast(`MIDI Learn armed — press a MIDI switch for ${slotDisplayName(blk)} (Esc to cancel)…`, true),
    )
    .catch(() => {});
}

function promptRenameSlot(slot: number, block: SlotBlock) {
  openRenameSlotModal(slot, block, (custom_name, custom_category, custom_color) =>
    apiPost<{ ok: boolean; display_name: string }>("/api/chain/slot/rename", {
      slot,
      custom_name,
      custom_category,
      custom_color,
      update_appearance: true,
    })
      .then((res) =>
        showToast(
          custom_name || custom_category || custom_color
            ? `Updated Slot ${slot + 1} (${res.display_name})`
            : `Reset Slot ${slot + 1} to defaults (${res.display_name})`,
          true,
        ),
      )
      .then(() => undefined),
  );
}

function promptSaveBlockPreset(slot: number, block: SlotBlock) {
  const dispName = slotDisplayName(block);
  openPromptModal(
    "Save Block Preset",
    {
      label: `Preset name for ${dispName} (Slot ${slot + 1})`,
      defaultValue: block.preset_name || dispName,
      placeholder: "e.g. Warm Lead Delay",
      confirmText: "Save Preset",
    },
    async (name) => {
      const res = await apiPost<{ ok: boolean; preset: { name: string } }>("/api/block-presets/save", {
        slot,
        name,
      });
      showToast(`Saved block preset "${res.preset.name}"`, true);
    },
  );
}

function openBlockPresetsForSlot(slot: number) {
  if (!state) return;
  const s = state;
  const block = s.rig.slots[slot] ?? null;
  openBlockPresetsModal({
    slot,
    block,
    canAddSlot: s.rig.slots.length < 32,
    presets: s.block_presets || [],
    onApplied: (res) => {
      selected = { kind: "slot", slot: res.slot };
      const msg =
        res.mode === "settings"
          ? `Applied preset "${res.name}"`
          : res.mode === "insert"
            ? `Inserted preset "${res.name}" at Slot ${res.slot + 1}`
            : `Loaded preset "${res.name}" into Slot ${res.slot + 1}`;
      showToast(msg, true);
      refresh();
    },
    onChanged: () => refresh(),
  });
}

async function insertSlotAt(insertAt: number, lane?: number, shiftSelectedIfBefore = false) {
  if (!state || state.rig.slots.length >= 32) return;
  const prevSel = selected;
  if (shiftSelectedIfBefore && selected.kind === "slot" && insertAt <= selected.slot) {
    selected = { kind: "slot", slot: selected.slot + 1 };
  }
  try {
    await apiPost<{ ok: boolean; slot: number }>("/api/chain/slot/add", {
      insert_at: insertAt,
      lane,
    });
  } catch {
    selected = prevSel;
  }
}

async function deleteSlot(slot: number) {
  if (!state || state.rig.slots.length <= 1) return;
  try {
    const res = await apiPost<{ ok: boolean; slot_count: number }>("/api/chain/slot/delete", { slot });
    if (selected.kind === "slot") {
      if (selected.slot >= res.slot_count) {
        selected = { kind: "slot", slot: Math.max(0, res.slot_count - 1) };
      } else if (selected.slot > slot) {
        selected = { kind: "slot", slot: selected.slot - 1 };
      }
    }
  } catch {
    // apiPost already shows a toast on error
  }
}

function render() {
  if (!state) return;
  closeSlotContextMenu();
  const s = state;
  // Sync full-screen Chromatic Tuner overlay when toggled via MIDI or another LAN client
  tuner.syncFromServer(Boolean(s.tuner_active));
  const isLearningTuner = s.midi_learn_target?.type === "tuner_toggle";
  const rig = s.rig;
  const activeSetlist = s.setlists.find((sl) => sl.id === s.active_setlist_id);
  const themeLabel = s.config.theme === "contrast" ? "Contrast" : s.config.theme === "sunlight" ? "Sunlight" : "Dark";
  const uiMode = getActiveUiMode(s.config);
  const vis = getActiveUiVisibility(s.config);
  const metersShown = isMetersEnabled() && vis.show_meters;
  const showChainTools =
    vis.show_meters || vis.show_cpu || vis.show_slot_badges || vis.show_di_loop || !vis.compact_top_menu;

  const emptySlotCount = rig.slots.filter((sl) => sl === null).length;
  const trimmableEmpty = rig.slots.length > 1 ? Math.min(emptySlotCount, rig.slots.length - 1) : 0;

  // Preserve viewport and inner container scroll offsets across full DOM rebuilds
  // so adjusting knobs/toggles (e.g., Slot EQ & Mix) never snaps the page back to top.
  const prevScrollX = window.scrollX;
  const prevScrollY = window.scrollY;
  const prevChainScrollLeft = document.getElementById("chainScroll")?.scrollLeft ?? 0;
  const prevHistScrollTop = document.getElementById("histPop")?.scrollTop ?? 0;
  const prevDrawerScrollTop = document.querySelector<HTMLElement>(".drawer-list")?.scrollTop ?? 0;
  const prevAppHeight = app.offsetHeight;
  if (prevAppHeight > 0) {
    app.style.minHeight = `${prevAppHeight}px`;
  }

  app.innerHTML = `
    <header class="topbar">
      <div class="rig-head">
        <button type="button" class="step-btn" id="prevRig" title="Previous rig (←)">‹</button>
        <button type="button" class="rig-pick" id="openDrawer" style="--rig-c:${escapeHtml(rig.color)}" title="Click: Open Rigs &amp; Setlists · Double-click or Hold: Rename &amp; Color">
          <span class="rig-pick-meta">
            <span class="color-dot" style="width:10px;height:10px;background:${escapeHtml(rig.color)};color:${escapeHtml(rig.color)};flex:none"></span>
            <span class="label-xs">${escapeHtml(activeSetlist ? activeSetlist.name : "All Rigs")}</span>
          </span>
          <h1>${escapeHtml(rig.name)}</h1>
        </button>
        <button type="button" class="step-btn" id="nextRig" title="Next rig (→)">›</button>

        ${
          s.history.dirty
            ? `<span class="dirty-badge" title="${
                s.history.draft_saved_at
                  ? `Unsaved changes · Autosaved draft at ${escapeHtml(formatDraftTime(s.history.draft_saved_at))}`
                  : "Unsaved changes (autosaving draft…)"
              }">● Unsaved${s.history.draft_saved_at ? `<span class="draft-tag">· Draft saved</span>` : ""}</span>`
            : ""
        }

        <div class="undo-group">
          <button type="button" id="undoBtn" ${s.history.can_undo ? "" : "disabled"} title="Undo (⌘Z)">↶</button>
          <button type="button" id="redoBtn" ${s.history.can_redo ? "" : "disabled"} title="Redo (⇧⌘Z)">↷</button>
          <button type="button" id="compareBtn" class="${s.history.comparing_original ? "active" : ""}" ${s.history.dirty || s.history.comparing_original ? "" : "disabled"} title="A/B compare edited tone vs saved original">${s.history.comparing_original ? "Orig" : "A/B"}</button>
          <div class="pop-wrap">
            <button type="button" id="histBtn" title="Edit history">▾</button>
            <div class="popover left" id="histPop" ${openPop === "history" ? "" : "hidden"} style="width:260px;max-height:300px;overflow-y:auto">
              <div class="label-xs" style="margin-bottom:8px">Edit History (${s.history.entries.length})</div>
              <div style="display:flex;flex-direction:column;gap:4px">
                ${s.history.entries
                  .slice()
                  .reverse()
                  .map(
                    (e) => `<button type="button" class="btn ${e.is_current ? "primary" : ""}" style="justify-content:flex-start;font-size:12px;padding:5px 8px" data-jump="${e.index}">${escapeHtml(e.label)}</button>`,
                  )
                  .join("")}
              </div>
            </div>
          </div>
        </div>

        <button type="button" class="btn ${s.history.dirty ? "primary" : ""}" id="saveRig" title="Save Rig (⌘S)">Save</button>
        ${!vis.compact_top_menu ? `<button type="button" class="btn" id="saveRigAs">Save as…</button>` : ""}

        <div class="pop-wrap">
          <button type="button" class="btn" id="rigMenuBtn" title="More rig actions">⋯</button>
          <div class="popover left" id="rigMenuPop" ${openPop === "rigMenu" ? "" : "hidden"} style="min-width:210px;display:${openPop === "rigMenu" ? "flex" : "none"};flex-direction:column;gap:5px">
            ${vis.compact_top_menu ? `<button type="button" class="btn" id="saveRigAs">Save Rig As…</button>` : ""}
            ${s.history.dirty ? `<button type="button" class="btn danger" id="actDiscardDraft">↺ Revert to Saved</button>` : ""}
            <button type="button" class="btn" id="actNewRig">+ New Rig</button>
            <button type="button" class="btn" id="actRenameRig">Rename Rig…</button>
            <button type="button" class="btn" id="actExportRig">Export Rig (.rig.json)</button>
            <button type="button" class="btn" id="actImportRig">Import Rig (.json)…</button>
            <button type="button" class="btn primary" id="actSyncModal">⇄ Sync &amp; Backup…</button>
            <button type="button" class="btn danger" id="actDeleteRig">Delete Rig…</button>
          </div>
          <input id="importRigFile" type="file" accept=".json,application/json" hidden />
        </div>
      </div>

      <div class="top-right">
        <a href="/perform" class="btn" id="performNavLink">Perform</a>
        ${
          !vis.compact_top_menu
            ? `
        <button type="button" class="btn" id="assignBtn">Assign / MIDI</button>
        <button type="button" class="btn btn-truncate ${s.config.output_device ? "" : "warn-pill"}" id="settingsBtn" title="${s.config.output_device ? `Audio · ${escapeHtml(s.config.output_device)}` : "Select Audio Interface"}">${s.config.output_device ? `Audio · ${escapeHtml(s.config.output_device)}` : "Select Audio Interface"}</button>
        <button type="button" class="btn ${isGlobalEqOpen() ? "active-pill" : ""}" id="eqBtn" title="Global 4-Band Parametric EQ (${s.config.global_eq.enabled ? "On" : "Off"})">EQ</button>
        <button type="button" class="btn ${isLearningTuner ? "warn-pill" : tuner.isOpen() ? "active-pill" : ""}" id="tunerBtn" title="Chromatic Tuner (T) · Right-click to MIDI Learn">${isLearningTuner ? "Tuner (MIDI…)" : "Tuner"}</button>

        <div class="pop-wrap">
          ${(() => {
            const tapBadge = findTapTempoBadge(s);
            const isLearningTap = s.midi_learn_target?.type === "tap_tempo";
            const beatMs = (60000 / Math.max(30, Math.min(260, rig.tempo_bpm || 120))).toFixed(1);
            return `<button type="button" class="tempo-btn ${isLearningTap ? "warn-pill" : ""}" id="tempoBtn" title="${tapBadge ? `Tap tempo / BPM · MIDI: ${escapeHtml(tapBadge)} · Right-click to re-learn MIDI CC` : "Tap tempo / BPM · Right-click to MIDI Learn CC"}">
            <span class="tempo-led" style="--beat-ms:${beatMs}ms" aria-hidden="true"></span>
            <span class="label-xs">${isLearningTap ? "MIDI…" : tapBadge ? `Tempo · ${escapeHtml(tapBadge)}` : "Tempo"}</span>
            <strong>${rig.tempo_bpm.toFixed(1)} BPM</strong>
          </button>
          <div class="popover" id="tempoPop" ${openPop === "tempo" ? "" : "hidden"} style="width:252px">
            <div style="display:flex;flex-direction:column;gap:10px">
              <button type="button" class="btn primary" id="tapPad" style="justify-content:center;padding:14px;font-size:15px">TAP TEMPO</button>
              <div style="display:flex;gap:6px">
                <button type="button" class="btn" id="bpmDec">−1</button>
                <input type="number" class="input-field" id="bpmInput" min="30" max="260" step="0.5" value="${rig.tempo_bpm}" style="flex:1;text-align:center" />
                <button type="button" class="btn" id="bpmInc">+1</button>
              </div>
              <button type="button" class="btn ${isLearningTap ? "warn-pill" : tapBadge ? "active-pill" : ""}" id="tempoMidiLearnBtn" style="justify-content:center;font-size:12px" title="Step on a MIDI CC footswitch to bind 4-tap Tap Tempo">${isLearningTap ? "Listening for MIDI CC… (Esc)" : tapBadge ? `MIDI Tap: ${escapeHtml(tapBadge)} (Re-learn)` : "Learn MIDI CC for Tap Tempo"}</button>
            </div>
          </div>`;
          })()}
        </div>

        <div class="pop-wrap">
          <button type="button" class="conn-pill ${wsConnected ? "" : "off"}" id="lanBtn" title="Audio engine & LAN iPad remote">
            <span class="dot"></span>
            <span id="connText">Live</span>
          </button>
          <div class="popover" id="lanPop" ${openPop === "lan" ? "" : "hidden"} style="width:330px">
            <div style="display:flex;flex-direction:column;gap:12px">
              <div class="label-xs">iPad / Phone LAN Remote (Perform Mode)</div>
              <div style="display:grid;grid-template-columns:132px 1fr;gap:12px;align-items:center">
                <div class="qr-box">${s.lan.qr_perform_svg}</div>
                <div style="display:flex;flex-direction:column;gap:8px;min-width:0">
                  <div style="font-size:12px;color:var(--muted)">Scan on your iPad or phone on the same Wi-Fi:</div>
                  <a href="${escapeHtml(s.lan.perform_url)}" target="_blank" style="color:var(--accent);font-size:12px;word-break:break-all">${escapeHtml(s.lan.perform_url)}</a>
                  <button type="button" class="btn" id="copyLanUrl" style="font-size:12px;padding:5px 8px">Copy URL</button>
                </div>
              </div>
              <div style="border-top:1px solid var(--line);padding-top:10px;display:flex;justify-content:space-between;align-items:center;gap:8px;font-size:12px;flex-wrap:wrap">
                <span style="color:var(--muted)">DI Loops</span>
                <div class="test-guitar-group">
                  <select class="test-style-sel" id="lanTestStyle" title="Last 7 played DI guitar loops" style="max-width:165px">
                    ${(() => {
                      const recent = (s.recent_di_wavs || []).slice(0, 7);
                      const rigDef = s.rig.default_di_wav || null;
                      const isDef = (p: string | null | undefined) => {
                        if (!rigDef || !p) return false;
                        const a = rigDef.replace(/\\/g, "/");
                        const b = p.replace(/\\/g, "/");
                        return a === b || (a.startsWith("di/") && b.endsWith("/" + a));
                      };
                      const defActions = `${s.test_wav_path && !isDef(s.test_wav_path) ? `<option value="__set_default__">★ Set Current as Rig Default</option>` : ""}${rigDef ? `<option value="__clear_default__">✕ Clear Rig Default DI</option>` : ""}`;
                      if (recent.length === 0) {
                        return `<option value="" selected>No DI loops yet…</option>${defActions}<option value="__browse__">Browse / Import .wav…</option>`;
                      }
                      const opts = recent
                        .map(
                          (d) =>
                            `<option value="${escapeHtml(d.path)}" ${s.test_wav_path === d.path ? "selected" : ""}>${isDef(d.path) ? "★ " : ""}${escapeHtml(d.name)}</option>`,
                        )
                        .join("");
                      return `${opts}${defActions}<option value="__browse__">Browse / Manage DI Loops…</option>`;
                    })()}
                  </select>
                  <button type="button" class="btn" id="lanRenameDiBtn" title="Rename current DI loop" ${s.test_wav_path ? "" : "disabled"} style="padding:5px 7px;font-size:12px;border-left:1px solid var(--btn-line)">✎</button>
                  <button type="button" class="btn" id="lanLoadWavBtn" title="Browse &amp; manage recorded DI .wav loops" style="padding:5px 7px;font-size:12px;border-left:1px solid var(--btn-line)">📂</button>
                  <button type="button" class="btn ${s.di_recording ? "rec-active" : "rec-btn"}" id="lanRecDiBtn" title="${s.di_recording ? "Stop recording and loop your dry DI riff" : "Record a dry DI guitar loop from your audio interface"}" style="padding:5px 8px;font-size:12px;border-left:1px solid var(--btn-line)">${s.di_recording ? "■ Stop Rec" : "● Rec"}</button>
                  <button type="button" class="btn ${s.test_tone ? "warn-pill" : ""}" id="toggleTestTone" style="font-size:12px;padding:5px 10px;border-left:1px solid var(--btn-line)">${s.test_tone ? "■ Stop" : "▶ Play"}</button>
                </div>
              </div>
              <div style="border-top:1px solid var(--line);padding-top:10px;display:flex;justify-content:space-between;align-items:center;gap:8px;font-size:12px;flex-wrap:wrap">
                <span style="color:var(--muted)">Engine</span>
                <div style="display:flex;gap:6px;flex-wrap:wrap">
                  <button type="button" class="btn ${isMetersEnabled() ? "primary" : ""}" id="lanMetersBtn" style="font-size:12px;padding:5px 9px" title="Toggle all live level meters on or off to minimize CPU/UI overhead">Meters: ${isMetersEnabled() ? "ON" : "OFF"}</button>
                  <button type="button" class="btn" id="lanRestartAudioBtn" style="font-size:12px;padding:5px 9px" title="Tear down and re-open audio streams without closing RigFoundry">↻ Restart Audio</button>
                  <button type="button" class="btn danger" id="lanRestartAppBtn" style="font-size:12px;padding:5px 9px" title="Restart the RigFoundry process cleanly">⟳ Restart RigFoundry</button>
                </div>
              </div>
            </div>
          </div>
        </div>
        <button type="button" class="btn" id="uiModeQuickBtn" title="${uiMode === "simple" ? "Click to switch to Advanced UI" : "Click to switch to Basic UI · Right-click or use ⚙ for UI Layout &amp; Profiles"}">${uiMode === "simple" ? "Basic" : "Advanced"}</button>
        ${uiMode !== "simple" ? `<button type="button" class="btn" id="uiLayoutBtn" title="UI Layout &amp; Profiles" style="padding:6px 8px">⚙</button>` : ""}`
            : `
        <button type="button" class="btn ${isLearningTuner ? "warn-pill" : tuner.isOpen() ? "active-pill" : ""}" id="tunerBtn" title="Chromatic Tuner (T) · Right-click to MIDI Learn">${isLearningTuner ? "Tuner (MIDI…)" : "Tuner"}</button>
        <button type="button" class="btn" id="uiModeQuickBtn" title="${uiMode === "simple" ? "Click to switch to Advanced UI" : "Click to switch to Basic UI"}">${uiMode === "simple" ? "Basic" : "Advanced"}</button>
        <div class="pop-wrap">
          <button type="button" class="btn ${openPop === "appMenu" ? "active-pill" : ""} ${s.config.output_device ? "" : "warn-pill"}" id="appMenuBtn" title="Settings, Audio, EQ, MIDI, Tempo &amp; UI Mode">
            ⚙ Menu
          </button>
          <div class="popover app-menu-pop" id="appMenuPop" ${openPop === "appMenu" ? "" : "hidden"}>
            <div class="app-menu-sec">
              <div class="app-menu-row">
                <span class="label-xs">Interface Mode</span>
                <div class="seg" id="menuUiModeSeg">
                  <button type="button" data-uimode="simple" class="${uiMode === "simple" ? "active" : ""}">Basic</button>
                  <button type="button" data-uimode="advanced" class="${uiMode === "advanced" ? "active" : ""}">Advanced</button>
                </div>
              </div>
              <button type="button" class="btn menu-item" id="uiLayoutBtn"><span>Customize UI Layout…</span><span class="app-menu-sub">Show / Hide</span></button>
            </div>

            <div class="app-menu-sec">
              <button type="button" class="btn menu-item ${s.config.output_device ? "" : "warn-pill"}" id="settingsBtn"><span>Audio Settings…</span><span class="app-menu-sub">${escapeHtml(s.config.output_device || "Select Device")}</span></button>
              <button type="button" class="btn menu-item ${isGlobalEqOpen() ? "active-pill" : ""}" id="eqBtn"><span>Global EQ</span><span class="app-menu-sub">${s.config.global_eq.enabled ? "On" : "Off"}</span></button>
              <button type="button" class="btn menu-item" id="assignBtn"><span>Assign / MIDI…</span><span class="app-menu-sub">Footswitches</span></button>
              <button type="button" class="btn menu-item" id="menuSyncBtn"><span>⇄ Sync &amp; Backup…</span><span class="app-menu-sub">LAN / Bundle</span></button>
            </div>

            <div class="app-menu-sec">
              <div class="app-menu-row">
                <span class="label-xs">Tempo</span>
                <div style="display:flex;align-items:center;gap:4px">
                  <button type="button" class="btn" id="bpmDec" style="padding:3px 7px;font-size:12px">−1</button>
                  <button type="button" class="btn primary" id="tapPad" style="padding:3px 9px;font-size:12px;display:inline-flex;align-items:center;gap:6px" title="Tap Tempo"><span class="tempo-led" style="--beat-ms:${(60000 / Math.max(30, Math.min(260, rig.tempo_bpm || 120))).toFixed(1)}ms" aria-hidden="true"></span>${rig.tempo_bpm.toFixed(1)} BPM</button>
                  <button type="button" class="btn" id="bpmInc" style="padding:3px 7px;font-size:12px">+1</button>
                  ${(() => {
                    const tb = findTapTempoBadge(s);
                    const learning = s.midi_learn_target?.type === "tap_tempo";
                    return `<button type="button" class="btn ${learning ? "warn-pill" : tb ? "active-pill" : ""}" id="tempoMidiLearnBtn" style="padding:3px 7px;font-size:11px" title="${tb ? `MIDI Tap Tempo: ${escapeHtml(tb)} (click to re-learn)` : "Learn MIDI CC for Tap Tempo"}">${learning ? "…" : "M"}</button>`;
                  })()}
                </div>
              </div>
              <div class="app-menu-row">
                <span class="label-xs">Controls</span>
                <div class="seg" id="ctrlSeg">
                  <button type="button" data-cm="auto" class="${ctrlMode === "auto" ? "active" : ""}">Auto</button>
                  <button type="button" data-cm="knobs" class="${ctrlMode === "knobs" ? "active" : ""}">Knobs</button>
                  <button type="button" data-cm="sliders" class="${ctrlMode === "sliders" ? "active" : ""}">Sliders</button>
                </div>
              </div>
              <div class="app-menu-row">
                <span class="label-xs">Theme</span>
                <button type="button" class="btn" id="themeBtn" style="padding:4px 10px;font-size:12px">◐ ${themeLabel}</button>
              </div>
            </div>

            <div class="app-menu-sec">
              <div class="app-menu-row">
                <span class="label-xs">LAN &amp; Engine</span>
                <span style="font-size:11px;color:${wsConnected ? "var(--accent)" : "var(--danger)"}">${wsConnected ? "● Live" : "○ Offline"}</span>
              </div>
              <div style="display:flex;gap:5px;flex-wrap:wrap">
                <button type="button" class="btn" id="copyLanUrl" style="font-size:11px;padding:4px 8px;flex:1">Copy iPad URL</button>
                <button type="button" class="btn" id="lanRestartAudioBtn" style="font-size:11px;padding:4px 8px">↻ Audio</button>
                <button type="button" class="btn danger" id="lanRestartAppBtn" style="font-size:11px;padding:4px 8px">⟳ Restart</button>
              </div>
            </div>
          </div>
        </div>`
        }
      </div>
    </header>

    ${
      s.history.restored_from_draft && s.history.dirty && dismissedDraftBannerRigId !== rig.id
        ? `<div class="draft-banner" id="draftRecoveryBanner">
            <div class="draft-banner-msg">
              <span class="draft-banner-dot"></span>
              <span><strong>Autosaved draft restored</strong> for <strong>${escapeHtml(rig.name)}</strong>${
                s.history.draft_saved_at ? ` <span style="color:var(--muted)">(saved ${escapeHtml(formatDraftTime(s.history.draft_saved_at))})</span>` : ""
              }</span>
            </div>
            <div class="draft-banner-actions">
              <button type="button" class="btn primary" id="draftBannerSave">Save Rig</button>
              <button type="button" class="btn danger" id="draftBannerDiscard">Discard &amp; Revert</button>
              <button type="button" class="btn" id="draftBannerDismiss" title="Dismiss banner">✕</button>
            </div>
          </div>`
        : ""
    }

    <main class="editor-main">
      <section class="panel">
        ${
          showChainTools
            ? `<div class="chain-tools">
          ${
            vis.show_meters || vis.show_cpu
              ? `<div class="meter-strip">
            ${
              vis.show_meters
                ? isMetersEnabled()
                  ? `<div class="pop-wrap">
              <button type="button" class="meter-pop-btn ${openPop === "meters" ? "active" : ""}" id="metersPopBtn" title="Click for Stereo L/R Gain-Staging Meters · Click red CLIP LED to reset">
                <span class="meter-bar-wrap">
                  <span class="meter-tag">IN</span>
                  <span class="meter-track">
                    <span class="meter-fill" id="meterIn"></span>
                    <span class="meter-peak" id="meterInPeak"></span>
                  </span>
                  <span class="meter-db" id="meterInDb">-∞</span>
                  <span class="clip-led" id="clipInLed" title="Input clip indicator (click to clear)"></span>
                </span>
                <span class="meter-sep"></span>
                <span class="meter-bar-wrap">
                  <span class="meter-tag">GATE</span>
                  <span class="gate-led" id="gateLed"></span>
                </span>
                <span class="meter-sep"></span>
                <span class="meter-bar-wrap">
                  <span class="meter-tag">OUT</span>
                  <span class="meter-track">
                    <span class="meter-fill" id="meterOut"></span>
                    <span class="meter-peak" id="meterOutPeak"></span>
                  </span>
                  <span class="meter-db" id="meterOutDb">-∞</span>
                  <span class="clip-led" id="clipOutLed" title="Output clip indicator (click to clear)"></span>
                </span>
                <span class="meter-caret">▾</span>
              </button>
              <div class="popover left" id="meterPop" ${openPop === "meters" ? "" : "hidden"} style="width:min(395px, calc(100vw - 32px))">
                <div class="meter-pop-grid">
                  <div class="meter-pop-head">
                    <span class="label-xs">Stereo Gain-Staging Meters</span>
                    <div style="display:flex;gap:6px">
                      <button type="button" class="btn" id="resetMeterPeaksBtn" style="padding:3px 9px;font-size:11px">Reset Peaks</button>
                      <button type="button" class="btn" id="popDisableMetersBtn" style="padding:3px 9px;font-size:11px" title="Turn off all live level meters to reduce CPU/UI load">Disable</button>
                    </div>
                  </div>

                  <div class="meter-pop-section">
                    <div class="meter-pop-sec-head">
                      <span class="meter-sec-title">INPUT <span class="meter-sec-sub">Post-Gain / Gate</span></span>
                      <span class="meter-meta-val" id="mpInMax">Max -∞ dB</span>
                    </div>
                    <div class="cal-meter-row">
                      <span class="cal-ch">L</span>
                      <span class="cal-track"><span class="cal-fill" id="mpInL"></span><span class="cal-peak" id="mpInLPeak"></span></span>
                      <span class="cal-db" id="mpInLDb">-∞</span>
                      <span class="clip-led" id="mpInLClip" title="Input L clip"></span>
                    </div>
                    <div class="cal-meter-row">
                      <span class="cal-ch">R</span>
                      <span class="cal-track"><span class="cal-fill" id="mpInR"></span><span class="cal-peak" id="mpInRPeak"></span></span>
                      <span class="cal-db" id="mpInRDb">-∞</span>
                      <span class="clip-led" id="mpInRClip" title="Input R clip"></span>
                    </div>
                    ${renderCalRulerHtml()}
                  </div>

                  <div class="meter-pop-section">
                    <div class="meter-pop-sec-head">
                      <span class="meter-sec-title">OUTPUT <span class="meter-sec-sub">Master Stage</span></span>
                      <span class="meter-meta-val" id="mpOutMax">Max -∞ dB</span>
                    </div>
                    <div class="cal-meter-row">
                      <span class="cal-ch">L</span>
                      <span class="cal-track"><span class="cal-fill" id="mpOutL"></span><span class="cal-peak" id="mpOutLPeak"></span></span>
                      <span class="cal-db" id="mpOutLDb">-∞</span>
                      <span class="clip-led" id="mpOutLClip" title="Output L clip"></span>
                    </div>
                    <div class="cal-meter-row">
                      <span class="cal-ch">R</span>
                      <span class="cal-track"><span class="cal-fill" id="mpOutR"></span><span class="cal-peak" id="mpOutRPeak"></span></span>
                      <span class="cal-db" id="mpOutRDb">-∞</span>
                      <span class="clip-led" id="mpOutRClip" title="Output R clip"></span>
                    </div>
                    ${renderCalRulerHtml()}
                  </div>

                  <div class="meter-pop-footer">
                    <div class="meter-stat">
                      <span class="label-xs">Net Gain</span>
                      <span class="meter-stat-val" id="mpNetGain">—</span>
                    </div>
                    <div class="meter-stat">
                      <span class="label-xs">Headroom</span>
                      <span class="meter-stat-val" id="mpHeadroom">—</span>
                    </div>
                    <div class="meter-stat">
                      <span class="label-xs">Noise Gate</span>
                      <span class="meter-stat-val" id="mpGateState">—</span>
                    </div>
                  </div>
                </div>
              </div>
            </div>
            <button type="button" class="meter-toggle-btn" id="toggleMetersBtn" title="Disable all live level meters (lowest CPU / zero audio glitches)">Meters: ON</button>`
                  : `<button type="button" class="meter-toggle-btn off" id="toggleMetersBtn" title="Enable live level meters">Meters: OFF</button>`
                : ""
            }
            ${
              vis.show_cpu
                ? `<div class="pop-wrap">
              <button type="button" class="cpu-stat-btn ${openPop === "cpu" ? "active" : ""}" id="cpuStatBtn" title="Click for live per-slot DSP CPU breakdown">
                <span id="cpuStat">${escapeHtml(lastCpuStatText)}</span> ▾
              </button>
              <div class="popover left" id="cpuPop" ${openPop === "cpu" ? "" : "hidden"} style="width:320px">
                <div style="display:flex;flex-direction:column;gap:8px">
                  <div class="label-xs">Per-Slot DSP Profiler</div>
                  <div id="cpuPopMeta" style="font-size:11px;color:var(--muted)">Measuring…</div>
                  <div id="cpuPopBody" style="display:flex;flex-direction:column;gap:7px">
                    <div class="label-xs" style="opacity:.7">Collecting audio frames…</div>
                  </div>
                </div>
              </div>
            </div>`
                : ""
            }
          </div>`
              : ""
          }

          ${vis.show_slot_badges ? `<span class="label-xs" style="opacity:.75">Drag between blocks to insert · Right-click or hold for menu</span>` : ""}
          ${
            vis.show_slot_badges && trimmableEmpty > 0
              ? `<button type="button" class="btn" id="trimEmptySlotsBtn" style="padding:4px 9px;font-size:11px" title="Remove all ${trimmableEmpty} unused empty slot${trimmableEmpty === 1 ? "" : "s"} from this rig (Undo to restore)">Trim Empty (${trimmableEmpty})</button>`
              : ""
          }
          <span class="spacer"></span>

          ${
            vis.show_di_loop
              ? `<div class="test-guitar-group" title="Audition your signal chain with recorded dry DI .wav loops (last 7 played)">
            <button type="button" class="btn ${s.test_tone ? "warn-pill" : ""}" id="quickTestTone">${s.test_tone ? "■ Stop" : "▶ DI Loop"}</button>
            <select class="test-style-sel ${s.test_tone ? "playing" : ""}" id="quickTestStyle" aria-label="Recent DI guitar loops" style="max-width:210px">
              ${(() => {
                const recent = (s.recent_di_wavs || []).slice(0, 7);
                const rigDef = s.rig.default_di_wav || null;
                const isDef = (p: string | null | undefined) => {
                  if (!rigDef || !p) return false;
                  const a = rigDef.replace(/\\/g, "/");
                  const b = p.replace(/\\/g, "/");
                  return a === b || (a.startsWith("di/") && b.endsWith("/" + a));
                };
                const defActions = `${s.test_wav_path && !isDef(s.test_wav_path) ? `<option value="__set_default__">★ Set Current as Rig Default</option>` : ""}${rigDef ? `<option value="__clear_default__">✕ Clear Rig Default DI</option>` : ""}`;
                if (recent.length === 0) {
                  return `<option value="" selected>No DI loops yet…</option>${defActions}<option value="__browse__">Browse / Import .wav…</option>`;
                }
                const opts = recent
                  .map(
                    (d) =>
                      `<option value="${escapeHtml(d.path)}" ${s.test_wav_path === d.path ? "selected" : ""}>${isDef(d.path) ? "★ " : ""}${escapeHtml(d.name)}</option>`,
                  )
                  .join("");
                return `${opts}${defActions}<option value="__browse__">Browse / Manage DI Loops…</option>`;
              })()}
            </select>
            <button type="button" class="btn" id="quickRenameDiBtn" title="Rename current DI loop" ${s.test_wav_path ? "" : "disabled"} style="padding:5px 8px;border-left:1px solid var(--btn-line)">✎</button>
            <button type="button" class="btn" id="quickLoadWavBtn" title="Browse &amp; manage recorded dry DI .wav loops" style="padding:5px 8px;border-left:1px solid var(--btn-line)">📂</button>
            <button type="button" class="btn ${s.di_recording ? "rec-active" : "rec-btn"}" id="quickRecDiBtn" title="${s.di_recording ? "Stop recording and immediately loop your dry DI riff" : "Record a dry DI riff from your audio interface and loop it while dialing in your rig"}" style="padding:5px 9px;border-left:1px solid var(--btn-line)">${s.di_recording ? "■ Stop Rec" : "● Rec DI"}</button>
          </div>`
              : ""
          }

          ${
            !vis.compact_top_menu
              ? `<div class="seg" id="ctrlSeg">
            <button type="button" data-cm="auto" class="${ctrlMode === "auto" ? "active" : ""}">Auto</button>
            <button type="button" data-cm="knobs" class="${ctrlMode === "knobs" ? "active" : ""}">Knobs</button>
            <button type="button" data-cm="sliders" class="${ctrlMode === "sliders" ? "active" : ""}">Sliders</button>
          </div>
          <button type="button" class="btn" id="themeBtn">◐ ${themeLabel}</button>`
              : ""
          }
        </div>`
            : ""
        }

        <div class="chain-scroll" id="chainScroll">
          <div id="chainHost"></div>
        </div>
      </section>

      <section class="panel" id="blockEditor"></section>
    </main>

    ${drawerOpen ? renderDrawerHtml(s) : ""}
  `;

  // Smooth mouse-wheel horizontal scrolling over the signal chain
  const chainScroll = document.getElementById("chainScroll");
  chainScroll?.addEventListener("scroll", () => closeSlotContextMenu(), { passive: true });
  chainScroll?.addEventListener(
    "wheel",
    (e) => {
      if (Math.abs(e.deltaY) > Math.abs(e.deltaX) && chainScroll.scrollWidth > chainScroll.clientWidth) {
        e.preventDefault();
        chainScroll.scrollLeft += e.deltaY;
      }
    },
    { passive: false },
  );

  // Render SVG signal chain
  lastPaintedMask.clear();
  lastPaintedPeak.clear();
  const chainHost = document.getElementById("chainHost") as HTMLElement;
  renderSignalChain(chainHost, rig, selected, {
    onSelect: (sel) => {
      selected = sel;
      paramQuery = "";
      showAllParams = false;
      render();
    },
    onToggleBypass: (slot, nextEnabled) => {
      if (state?.rig.slots[slot]) {
        state.rig.slots[slot]!.enabled = nextEnabled;
        render();
      }
      apiPost("/api/chain/slot/bypass", { slot, enabled: nextEnabled });
    },
    onMoveSlot: (from, to, targetLane, insert = false) => {
      if (insert) {
        const dst = from < to ? Math.max(0, to - 1) : to;
        selected = { kind: "slot", slot: dst };
        if (state) {
          const [moved] = state.rig.slots.splice(from, 1);
          if (moved && targetLane !== undefined && moved.plugin_uid !== "builtin:split" && moved.plugin_uid !== "builtin:mix") {
            moved.lane = targetLane;
          }
          state.rig.slots.splice(dst, 0, moved);
          render();
        }
        apiPost("/api/chain/slot/move", { from, to, lane: targetLane, insert: true });
        return;
      }
      selected = { kind: "slot", slot: to };
      if (state) {
        const prevFromLane = state.rig.slots[from]?.lane ?? 0;
        if (from !== to) {
          const tmp = state.rig.slots[from];
          state.rig.slots[from] = state.rig.slots[to];
          state.rig.slots[to] = tmp;
        }
        if (targetLane !== undefined && state.rig.slots[to]) {
          const b = state.rig.slots[to]!;
          if (b.plugin_uid !== "builtin:split" && b.plugin_uid !== "builtin:mix") {
            b.lane = targetLane;
          }
        }
        if (from !== to && state.rig.slots[from]) {
          const b = state.rig.slots[from]!;
          if (b.plugin_uid !== "builtin:split" && b.plugin_uid !== "builtin:mix") {
            b.lane = prevFromLane;
          }
        }
        render();
      }
      apiPost("/api/chain/slot/move", { from, to, lane: targetLane });
    },
    onEmptySlotClick: (slot, lane) => {
      selected = { kind: "slot", slot };
      openPluginPicker(slot, () => refresh(), lane, s.config.recent_plugins || [], {
        onDeleteSlot: s.rig.slots.length > 1 ? () => deleteSlot(slot) : undefined,
      });
    },
    onInsertInSplit: async (insertAt, lane) => {
      const res = await apiPost<{ ok: boolean; slot: number }>("/api/chain/slot/add", { insert_at: insertAt, lane });
      selected = { kind: "slot", slot: res.slot };
      openPluginPicker(res.slot, () => refresh(), lane, s.config.recent_plugins || [], {
        onDeleteSlot: () => deleteSlot(res.slot),
      });
    },
    onAddSlot: () => {
      apiPost("/api/chain/slot/add", {});
    },
    onDeleteSlot: (slot) => {
      deleteSlot(slot);
    },
    onSlotContextMenu: (slot, anchorEl) => {
      openSlotContextMenu(slot, anchorEl);
    },
    onQuickMidiLearn: (slot) => {
      startQuickSlotMidiLearn(slot);
    },
  }, { showSlotBadges: vis.show_slot_badges, midiLearnTarget: s.midi_learn_target });

  // Render Block / IO Editor panel
  renderBlockEditor(document.getElementById("blockEditor") as HTMLElement, s);

  wireHeaderEvents(s);
  if (lastTelemetry && metersShown) {
    syncMetersDom(lastTelemetry, true);
  }

  // Restore scroll positions synchronously, then release temporary height lock
  const nextChainScroll = document.getElementById("chainScroll");
  if (nextChainScroll && prevChainScrollLeft > 0) {
    nextChainScroll.scrollLeft = prevChainScrollLeft;
  }
  const nextHistPop = document.getElementById("histPop");
  if (nextHistPop && prevHistScrollTop > 0) {
    nextHistPop.scrollTop = prevHistScrollTop;
  }
  const nextDrawerList = document.querySelector<HTMLElement>(".drawer-list");
  if (nextDrawerList && prevDrawerScrollTop > 0) {
    nextDrawerList.scrollTop = prevDrawerScrollTop;
  }
  if (prevScrollX !== 0 || prevScrollY !== 0) {
    window.scrollTo(prevScrollX, prevScrollY);
  }
  app.style.minHeight = "";
  if (window.scrollX !== prevScrollX || window.scrollY !== prevScrollY) {
    window.scrollTo(prevScrollX, prevScrollY);
  }
}

function renderDrawerHtml(s: FullStateDto): string {
  const activeSl = s.setlists.find((x) => x.id === s.active_setlist_id);
  const rigList = activeSl
    ? activeSl.rig_ids.map((id) => s.rigs.find((r) => r.id === id)).filter((x): x is NonNullable<typeof x> => !!x)
    : s.rigs;

  return `
    <div class="scrim" id="drawerScrim"></div>
    <aside class="drawer">
      <div style="display:flex;gap:8px;align-items:center">
        <select class="select-field" id="setlistSel" style="flex:1">
          <option value="">All Rigs (${s.rigs.length})</option>
          ${s.setlists.map((sl) => `<option value="${sl.id}" ${s.active_setlist_id === sl.id ? "selected" : ""}>${escapeHtml(sl.name)} (${sl.rig_ids.length})</option>`).join("")}
        </select>
        <button type="button" class="btn" id="manageSetlistsBtn" title="Create, rename, delete, and reorder setlists">Manage</button>
        <button type="button" class="btn" id="closeDrawer">✕</button>
      </div>
      <input type="search" class="input-field" id="rigSearch" placeholder="Filter rigs…" />
      <ol class="rig-list" id="rigListEl">
        ${rigList
          .map(
            (r) => `<li class="rig-row ${r.id === s.rig.id ? "current" : ""}" data-rig-id="${r.id}" style="--rig-c:${escapeHtml(r.color)}">
              <span class="color-dot" style="background:${escapeHtml(r.color)};color:${escapeHtml(r.color)}"></span>
              <div style="flex:1;min-width:0">
                <div style="font-weight:600;font-size:14px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(r.name)}${r.has_draft ? `<span class="rig-draft-pill">draft</span>` : ""}</div>
                <div style="font-size:11px;color:var(--muted)">${r.slot_count} blocks · ${r.tempo_bpm.toFixed(0)} BPM</div>
              </div>
            </li>`,
          )
          .join("")}
      </ol>
      <div style="display:flex;gap:8px">
        <button type="button" class="btn primary" id="drawerNewRig" style="flex:1;justify-content:center">+ New Rig</button>
      </div>
    </aside>
  `;
}

function renderBlockEditor(el: HTMLElement, s: FullStateDto) {
  const mode = effectiveCtrlMode();
  const rig = s.rig;
  const vis = getActiveUiVisibility(s.config);
  const metersShown = isMetersEnabled() && vis.show_meters;

  if (selected.kind === "in") {
    const inp = { ...rig.input };
    const gatePct = dbToMeterPct(inp.gate_threshold_db);
    const gateOutOfRange = inp.gate_threshold_db < -60;
    el.innerHTML = `
      <div class="ed-head">
        <div class="ed-title">
          <div class="ed-icon" style="--cat:#3ddc97">IN</div>
          <div><h2>Rig Input &amp; Noise Gate</h2><div class="ed-sub">Hi-Z Guitar Pre-Processing</div></div>
        </div>
        <div class="ed-actions">
          <button type="button" class="btn ${inp.mono_to_stereo ? "primary" : ""}" id="inMonoBtn">Mono → Stereo: ${inp.mono_to_stereo ? "ON" : "OFF"}</button>
          <button type="button" class="btn on-btn ${inp.gate_enabled ? "is-on" : "is-off"}" id="inGateBtn">Gate: ${inp.gate_enabled ? "ON" : "OFF"}</button>
        </div>
      </div>
      ${
        metersShown
          ? `<div class="io-meter-card">
        <div class="io-meter-top">
          <div class="io-meter-title">
            <span class="label-xs">Input Level &amp; Gate Threshold</span>
            <span class="io-status-pill ${inp.gate_enabled ? "closed" : "off"}" id="ioInGateBadge">${inp.gate_enabled ? "GATE CLOSED" : "GATE OFF"}</span>
            <span class="io-marker-legend ${inp.gate_enabled ? "" : "dim"}" id="ioGateThreshLabel"><span class="legend-swatch amber"></span>Thresh ${inp.gate_threshold_db.toFixed(0)} dB</span>
          </div>
          <div class="io-meter-readouts">
            <span class="io-readout">Peak <strong id="ioInPeakDb">-∞ dB</strong></span>
            <span class="io-readout">Max <strong id="ioInMaxDb">-∞ dB</strong></span>
            <button type="button" class="io-clip-pill" id="ioInClip" title="Input clip latched (click to clear)">CLIP</button>
            <button type="button" class="btn" id="ioInResetBtn" style="padding:2px 8px;font-size:11px">Reset</button>
          </div>
        </div>
        <div class="cal-meter-row lg">
          <span class="cal-ch">L</span>
          <span class="cal-track lg">
            <span class="cal-fill" id="ioInL"></span>
            <span class="cal-peak" id="ioInLPeak"></span>
            <span class="cal-marker gate ${inp.gate_enabled ? "" : "dim"} ${gateOutOfRange ? "clamped" : ""}" id="ioGateMarkerL" style="left:${gatePct.toFixed(1)}%" title="Noise Gate Threshold"></span>
          </span>
          <span class="cal-db" id="ioInLDb">-∞</span>
        </div>
        <div class="cal-meter-row lg">
          <span class="cal-ch">R</span>
          <span class="cal-track lg">
            <span class="cal-fill" id="ioInR"></span>
            <span class="cal-peak" id="ioInRPeak"></span>
            <span class="cal-marker gate ${inp.gate_enabled ? "" : "dim"} ${gateOutOfRange ? "clamped" : ""}" id="ioGateMarkerR" style="left:${gatePct.toFixed(1)}%" title="Noise Gate Threshold"></span>
          </span>
          <span class="cal-db" id="ioInRDb">-∞</span>
        </div>
        ${renderCalRulerHtml()}
      </div>`
          : ""
      }
      <div class="param-grid ${mode === "sliders" ? "sliders-mode" : ""}" id="inKnobs"></div>
    `;
    const grid = el.querySelector("#inKnobs") as HTMLElement;
    const push = () => sendIoThrottled("/api/io/input", inp);
    grid.appendChild(createKnobControl({
      label: "Input Gain",
      norm: (inp.gain_db + 18) / 36,
      defaultNorm: 0.5,
      formatValue: (n) => `${(-18 + n * 36).toFixed(1)} dB`,
      parseValue: parseLinear(-18, 18),
      mode,
      onChange: (n) => { inp.gain_db = -18 + n * 36; push(); },
    }));
    grid.appendChild(createKnobControl({
      label: "Gate Thresh",
      norm: (inp.gate_threshold_db + 90) / 80,
      defaultNorm: (-58 + 90) / 80,
      formatValue: (n) => `${(-90 + n * 80).toFixed(0)} dB`,
      parseValue: parseLinear(-90, -10),
      mode,
      onChange: (n) => {
        inp.gate_threshold_db = -90 + n * 80;
        const pct = dbToMeterPct(inp.gate_threshold_db).toFixed(1);
        const clamped = inp.gate_threshold_db < -60;
        for (const id of ["ioGateMarkerL", "ioGateMarkerR"]) {
          const m = document.getElementById(id);
          if (m) {
            m.style.left = `${pct}%`;
            m.classList.toggle("clamped", clamped);
          }
        }
        const lbl = document.getElementById("ioGateThreshLabel");
        if (lbl) {
          lbl.innerHTML = `<span class="legend-swatch amber"></span>Thresh ${inp.gate_threshold_db.toFixed(0)} dB`;
        }
        push();
      },
    }));
    grid.appendChild(createKnobControl({
      label: "Gate Release",
      norm: (inp.gate_release_ms - 10) / 490,
      defaultNorm: 70 / 490,
      formatValue: (n) => `${Math.round(10 + n * 490)} ms`,
      parseValue: parseLinear(10, 500),
      mode,
      onChange: (n) => { inp.gate_release_ms = 10 + n * 490; push(); },
    }));
    el.querySelector("#inMonoBtn")?.addEventListener("click", () => {
      inp.mono_to_stereo = !inp.mono_to_stereo;
      apiPost("/api/io/input", inp);
    });
    el.querySelector("#inGateBtn")?.addEventListener("click", () => {
      inp.gate_enabled = !inp.gate_enabled;
      apiPost("/api/io/input", inp);
    });
    el.querySelector("#ioInClip")?.addEventListener("click", () => resetMeterPeaks());
    el.querySelector("#ioInResetBtn")?.addEventListener("click", () => resetMeterPeaks());
    return;
  }

  if (selected.kind === "mix") {
    const mix = { ...rig.mix };
    el.innerHTML = `
      <div class="ed-head">
        <div class="ed-title">
          <div class="ed-icon" style="--cat:#3b82f6">MIX</div>
          <div><h2>Parallel Path Mixer</h2><div class="ed-sub">Balances Split Path A &amp; Path B</div></div>
        </div>
        <div class="ed-actions">
          <button type="button" class="btn ${mix.invert_b ? "warn-pill" : ""}" id="mixInvB">Phase B Invert: ${mix.invert_b ? "ON" : "OFF"}</button>
        </div>
      </div>
      <div class="param-grid ${mode === "sliders" ? "sliders-mode" : ""}" id="mixKnobs"></div>
    `;
    const grid = el.querySelector("#mixKnobs") as HTMLElement;
    const push = () => sendIoThrottled("/api/io/mix", mix);
    grid.appendChild(createKnobControl({
      label: "Path A Level",
      norm: (mix.level_a_db + 48) / 54,
      defaultNorm: 48 / 54,
      formatValue: (n) => `${(-48 + n * 54).toFixed(1)} dB`,
      parseValue: parseLinear(-48, 6),
      mode,
      onChange: (n) => { mix.level_a_db = -48 + n * 54; push(); },
    }));
    grid.appendChild(createKnobControl({
      label: "Path A Pan",
      norm: (mix.pan_a + 1) / 2,
      defaultNorm: 0.5,
      formatValue: (n) => { const p = Math.round((n * 2 - 1) * 100); return p === 0 ? "C" : p < 0 ? `L${-p}` : `R${p}`; },
      parseValue: parsePan,
      mode,
      onChange: (n) => { mix.pan_a = n * 2 - 1; push(); },
    }));
    grid.appendChild(createKnobControl({
      label: "Path B Level",
      norm: (mix.level_b_db + 48) / 54,
      defaultNorm: 48 / 54,
      formatValue: (n) => `${(-48 + n * 54).toFixed(1)} dB`,
      parseValue: parseLinear(-48, 6),
      mode,
      onChange: (n) => { mix.level_b_db = -48 + n * 54; push(); },
    }));
    grid.appendChild(createKnobControl({
      label: "Path B Pan",
      norm: (mix.pan_b + 1) / 2,
      defaultNorm: 0.5,
      formatValue: (n) => { const p = Math.round((n * 2 - 1) * 100); return p === 0 ? "C" : p < 0 ? `L${-p}` : `R${p}`; },
      parseValue: parsePan,
      mode,
      onChange: (n) => { mix.pan_b = n * 2 - 1; push(); },
    }));
    el.querySelector("#mixInvB")?.addEventListener("click", () => {
      mix.invert_b = !mix.invert_b;
      apiPost("/api/io/mix", mix);
    });
    return;
  }

  if (selected.kind === "out") {
    const out = { ...rig.output };
    const clipGuardPct = dbToMeterPct(SOFT_CLIP_GUARD_DB).toFixed(1);
    el.innerHTML = `
      <div class="ed-head">
        <div class="ed-title">
          <div class="ed-icon" style="--cat:#3ddc97">OUT</div>
          <div><h2>Rig Output Stage</h2><div class="ed-sub">Master Level, Balance &amp; Clip Guard</div></div>
        </div>
        <div class="ed-actions">
          <button type="button" class="btn ${rig.clear_spillover ? "warn-pill" : ""}" id="outSpilloverBtn" title="When Cut, switching into this rig flushes lingering reverb and delay tails from the previous rig">Prev Spillover: ${rig.clear_spillover ? "Cut" : "Keep"}</button>
          <button type="button" class="btn ${out.limiter_enabled ? "primary" : ""}" id="outLimBtn">Soft Clip Guard: ${out.limiter_enabled ? "ON" : "OFF"}</button>
        </div>
      </div>
      ${
        metersShown
          ? `<div class="io-meter-card">
        <div class="io-meter-top">
          <div class="io-meter-title">
            <span class="label-xs">Output Level &amp; Clip Guard</span>
            <span class="io-status-pill" id="ioOutHeadroom">Headroom —</span>
            <span class="io-marker-legend ${out.limiter_enabled ? "" : "dim"}"><span class="legend-swatch teal"></span>Soft Clip -0.7 dB ${out.limiter_enabled ? "" : "(OFF)"}</span>
          </div>
          <div class="io-meter-readouts">
            <span class="io-readout">Peak <strong id="ioOutPeakDb">-∞ dB</strong></span>
            <span class="io-readout">Max <strong id="ioOutMaxDb">-∞ dB</strong></span>
            <button type="button" class="io-clip-pill" id="ioOutClip" title="Output clip latched (click to clear)">CLIP</button>
            <button type="button" class="btn" id="ioOutResetBtn" style="padding:2px 8px;font-size:11px">Reset</button>
          </div>
        </div>
        <div class="cal-meter-row lg">
          <span class="cal-ch">L</span>
          <span class="cal-track lg">
            <span class="cal-fill" id="ioOutL"></span>
            <span class="cal-peak" id="ioOutLPeak"></span>
            <span class="cal-marker limiter ${out.limiter_enabled ? "active" : "dim"}" style="left:${clipGuardPct}%" title="Soft Clip Guard Knee (-0.7 dBFS)"></span>
          </span>
          <span class="cal-db" id="ioOutLDb">-∞</span>
        </div>
        <div class="cal-meter-row lg">
          <span class="cal-ch">R</span>
          <span class="cal-track lg">
            <span class="cal-fill" id="ioOutR"></span>
            <span class="cal-peak" id="ioOutRPeak"></span>
            <span class="cal-marker limiter ${out.limiter_enabled ? "active" : "dim"}" style="left:${clipGuardPct}%" title="Soft Clip Guard Knee (-0.7 dBFS)"></span>
          </span>
          <span class="cal-db" id="ioOutRDb">-∞</span>
        </div>
        ${renderCalRulerHtml()}
      </div>`
          : ""
      }
      <div class="param-grid ${mode === "sliders" ? "sliders-mode" : ""}" id="outKnobs"></div>
    `;
    const grid = el.querySelector("#outKnobs") as HTMLElement;
    const push = () => sendIoThrottled("/api/io/output", out);
    grid.appendChild(createKnobControl({
      label: "Rig Level",
      norm: (out.level_db + 24) / 36,
      defaultNorm: 24 / 36,
      formatValue: (n) => `${(-24 + n * 36).toFixed(1)} dB`,
      parseValue: parseLinear(-24, 12),
      mode,
      onChange: (n) => { out.level_db = -24 + n * 36; push(); },
    }));
    grid.appendChild(createKnobControl({
      label: "Balance",
      norm: (out.pan + 1) / 2,
      defaultNorm: 0.5,
      formatValue: (n) => { const p = Math.round((n * 2 - 1) * 100); return p === 0 ? "C" : p < 0 ? `L${-p}` : `R${p}`; },
      parseValue: parsePan,
      mode,
      onChange: (n) => { out.pan = n * 2 - 1; push(); },
    }));
    el.querySelector("#outSpilloverBtn")?.addEventListener("click", () => {
      apiPost("/api/rigs/spillover", { clear_spillover: !rig.clear_spillover });
    });
    el.querySelector("#outLimBtn")?.addEventListener("click", () => {
      out.limiter_enabled = !out.limiter_enabled;
      apiPost("/api/io/output", out);
    });
    el.querySelector("#ioOutClip")?.addEventListener("click", () => resetMeterPeaks());
    el.querySelector("#ioOutResetBtn")?.addEventListener("click", () => resetMeterPeaks());
    return;
  }

  // Slot selected
  if (selected.slot >= rig.slots.length) {
    selected = { kind: "slot", slot: Math.max(0, rig.slots.length - 1) };
  }
  const slot = selected.slot;
  const block = rig.slots[slot];
  const rt = s.slot_runtimes[slot];

  if (!block) {
    const canAddSlot = rig.slots.length < 32;
    const presetCount = (s.block_presets || []).length;
    el.innerHTML = `
      <div class="empty-cta">
        <div class="label-xs">Slot ${slot + 1} is empty</div>
        <div style="display:flex;gap:8px;flex-wrap:wrap;justify-content:center">
          <button type="button" class="btn primary" id="addSlotBtn">+ Add AU, VST3, LV2, or Built-in DSP Block</button>
          ${vis.show_editor_presets && presetCount > 0 ? `<button type="button" class="btn" id="emptyBlockPresetsBtn" title="Load a saved global block preset into Slot ${slot + 1}">★ Block Presets (${presetCount})</button>` : ""}
          ${vis.show_editor_slot_nav && canAddSlot ? `<button type="button" class="btn" id="emptyInsBeforeBtn" title="Insert a new empty slot before Slot ${slot + 1}">+ Before</button>` : ""}
          ${vis.show_editor_slot_nav && canAddSlot ? `<button type="button" class="btn" id="emptyInsAfterBtn" title="Append a new empty slot after Slot ${slot + 1}">+ After</button>` : ""}
          ${vis.show_editor_slot_nav && rig.slots.length > 1 ? `<button type="button" class="btn danger" id="deleteEmptySlotBtn" title="Remove this empty slot from the chain">Remove Slot</button>` : ""}
        </div>
      </div>
    `;
    el.querySelector("#addSlotBtn")?.addEventListener("click", () =>
      openPluginPicker(slot, () => refresh(), 0, s.config.recent_plugins || [], {
        onDeleteSlot: rig.slots.length > 1 ? () => deleteSlot(slot) : undefined,
      }),
    );
    el.querySelector("#emptyBlockPresetsBtn")?.addEventListener("click", () => openBlockPresetsForSlot(slot));
    el.querySelector("#emptyInsBeforeBtn")?.addEventListener("click", () => insertSlotAt(slot, undefined, true));
    el.querySelector("#emptyInsAfterBtn")?.addEventListener("click", () => insertSlotAt(slot + 1, undefined, false));
    el.querySelector("#deleteEmptySlotBtn")?.addEventListener("click", () => deleteSlot(slot));
    return;
  }

  const dispCat = slotDisplayCategory(block);
  const catColor = blockAccentColor(block.plugin_uid, dispCat, block.custom_color);
  const presets = rt?.presets || [];
  const allParams = rt?.params || [];
  const pinnedSet = new Set(block.pinned_params || []);
  const inSplit = isSlotInsideSplit(rig, slot);
  const isSplitBlock = block.plugin_uid === "builtin:split";
  const isMixBlock = block.plugin_uid === "builtin:mix";
  const maxSlotIdx = rig.slots.length - 1;

  const customLabels = block.param_labels || {};

  // Filter & order parameters (pinned first; collapse huge plugin param lists behind search / "Show all")
  const q = paramQuery.trim().toLowerCase();
  let visibleParams = allParams;
  if (q) {
    visibleParams = allParams.filter((p) => {
      const custom = customLabels[String(p.index)] || "";
      return p.name.toLowerCase().includes(q) || custom.toLowerCase().includes(q);
    });
  } else if (!showAllParams && allParams.length > 16) {
    const pinnedList = allParams.filter((p) => pinnedSet.has(p.index));
    visibleParams = pinnedList.length > 0 ? pinnedList : allParams.slice(0, 16);
  } else {
    visibleParams = [
      ...allParams.filter((p) => pinnedSet.has(p.index)),
      ...allParams.filter((p) => !pinnedSet.has(p.index)),
    ];
  }

  const isConvReverb = block.plugin_uid === "builtin:conv_reverb";
  const isTapeEcho = block.plugin_uid === "builtin:delay";
  const isFileBlock = block.plugin_uid === "builtin:ir_cab" || block.plugin_uid === "builtin:nam";
  const dispName = slotDisplayName(block);
  const hasCustomName = !!block.custom_name?.trim() && dispName !== block.name;

  el.innerHTML = `
    <div class="ed-head">
      <div class="ed-title">
        <div class="ed-icon ${!isSplitBlock && !isMixBlock ? "editable" : ""}" id="edBlockIcon" style="--cat:${catColor}" title="${!isSplitBlock && !isMixBlock ? "Click to customize label, icon &amp; color" : ""}">${blockGlyphSvg(block.plugin_uid, dispCat)}</div>
        <div>
          <div class="ed-title-row">
            <h2 class="${!isSplitBlock && !isMixBlock ? "ed-title-editable" : ""}" id="edBlockTitle" title="${!isSplitBlock && !isMixBlock ? "Click to customize label, icon &amp; color" : ""}">${escapeHtml(dispName)}</h2>
            ${
              !isSplitBlock && !isMixBlock
                ? `<button type="button" class="slot-rename-btn" id="renameBlockBtn" title="Customize label, icon &amp; color (e.g. OD, Morning Glory)">✎</button>`
                : ""
            }
          </div>
          <div class="ed-sub">Slot ${slot + 1}${inSplit ? ` · Path ${block.lane === 1 ? "B" : "A"}` : ""}${hasCustomName ? ` · ${escapeHtml(block.name)}` : ""} · ${escapeHtml(block.manufacturer)} · ${CATEGORY_LABEL[dispCat]} · <span class="pill ${block.format}">${block.format === "builtin" ? "DSP" : block.format.toUpperCase()}</span></div>
        </div>
      </div>
      ${
        metersShown
          ? `<div class="slot-meter-group">
        <button type="button" class="slot-meter-strip" id="slotMeterStrip" title="Slot ${slot + 1} Pre/Post Level (IN → OUT) · Click to reset peak hold &amp; clip LEDs">
          <span class="meter-bar-wrap">
            <span class="meter-tag">IN</span>
            <span class="meter-track sm">
              <span class="meter-fill" id="slotMeterIn"></span>
              <span class="meter-peak" id="slotMeterInPeak"></span>
            </span>
            <span class="meter-db" id="slotMeterInDb">-∞</span>
            <span class="clip-led" id="slotClipInLed"></span>
          </span>
          <span class="slot-meter-delta" id="slotMeterDelta">→</span>
          <span class="meter-bar-wrap">
            <span class="meter-tag">OUT</span>
            <span class="meter-track sm">
              <span class="meter-fill" id="slotMeterOut"></span>
              <span class="meter-peak" id="slotMeterOutPeak"></span>
            </span>
            <span class="meter-db" id="slotMeterOutDb">-∞</span>
            <span class="clip-led" id="slotClipOutLed"></span>
          </span>
        </button>
        ${
          !isSplitBlock && !isMixBlock
            ? `<button type="button" class="btn slot-unity-btn" id="slotUnityBtn" title="Auto-adjust this slot's output trim so OUT RMS matches IN RMS (play audio or DI loop first)">⚖ Unity</button>`
            : ""
        }
      </div>`
          : ""
      }
      <div class="ed-actions">
        ${
          inSplit
            ? `<div class="seg" id="laneSeg" title="Assign this block to Path A or Path B">
                <button type="button" data-lane="0" class="${block.lane === 0 ? "active" : ""}">Path A</button>
                <button type="button" data-lane="1" class="${block.lane === 1 ? "active" : ""}">Path B</button>
              </div>`
            : ""
        }
        ${
          vis.show_editor_presets && presets.length > 0
            ? `<select class="select-field" id="presetSel" title="Factory plugin preset">
                <option value="">Preset${block.preset_name ? `: ${escapeHtml(block.preset_name)}` : "s…"}</option>
                ${presets.map((p) => `<option value="${p.preset_number}">${escapeHtml(p.name)}</option>`).join("")}
              </select>`
            : ""
        }
        ${rt?.has_gui ? `<button type="button" class="btn primary" id="openGuiBtn">Open Plugin UI</button>` : ""}
        ${
          vis.show_editor_slot_nav
            ? `<button type="button" class="btn" id="moveLeftBtn" ${slot === 0 ? "disabled" : ""} title="Move block left">‹</button>
        <button type="button" class="btn" id="moveRightBtn" ${slot >= maxSlotIdx ? "disabled" : ""} title="Move block right">›</button>
        <button type="button" class="btn" id="insertBeforeBtn" ${rig.slots.length >= 32 ? "disabled" : ""} title="Insert an empty slot before Slot ${slot + 1}">+ Before</button>
        <button type="button" class="btn" id="insertAfterBtn" ${rig.slots.length >= 32 ? "disabled" : ""} title="Append an empty slot after Slot ${slot + 1}">+ After</button>`
            : ""
        }
        ${vis.show_editor_presets && !isSplitBlock && !isMixBlock ? `<button type="button" class="btn" id="blockPresetsBtn" title="Save or load global Block Presets for any rig">★ Presets</button>` : ""}
        <button type="button" class="btn" id="changeBlockBtn">Change Plugin</button>
        ${
          vis.show_editor_slot_nav
            ? `<button type="button" class="btn danger" id="removeBlockBtn" title="Clear plugin from this slot (keep empty slot)">Clear</button>
        ${rig.slots.length > 1 ? `<button type="button" class="btn danger" id="deleteSlotBtn" title="Remove this slot and its block from the chain">Remove Slot</button>` : ""}`
            : ""
        }
        <button type="button" class="btn on-btn ${block.enabled ? "is-on" : "is-off"}" id="toggleSlotBtn">${block.enabled ? "On" : "Bypassed"}</button>
      </div>
    </div>

    ${
      isSplitBlock
        ? (() => {
            const mVal = Math.round((block.params["0"] ?? 0) * 3);
            const modes = ["Y-Split", "A/B Balance", "Crossover", "L / R Split"];
            return `<div style="display:flex;align-items:center;gap:10px;margin-bottom:14px;flex-wrap:wrap">
              <span class="label-xs">Split Mode</span>
              <div class="seg" id="splitModeSeg">
                ${modes.map((name, idx) => `<button type="button" data-sm="${idx}" class="${mVal === idx ? "active" : ""}">${name}</button>`).join("")}
              </div>
            </div>`;
          })()
        : ""
    }

    ${
      isConvReverb && rt?.ir_preview
        ? (() => {
            const pv = rt.ir_preview!;
            const pdNorm = block.params?.["2"] ?? 0.06;
            const lenNorm = block.params?.["3"] ?? 1.0;
            const lcNorm = block.params?.["4"] ?? 0.10;
            const hcNorm = block.params?.["5"] ?? 0.42;
            const revOn = (block.params?.["7"] ?? 0) >= 0.5;
            const lsNorm = block.params?.["9"] ?? 12 / 18;
            const hsNorm = block.params?.["10"] ?? 12 / 18;
            const shimNorm = block.params?.["11"] ?? 0;
            const shimPct = Math.round(shimNorm * 100);
            const modNorm = block.params?.["12"] ?? 0;
            const modPct = Math.round(modNorm * 100);
            const modRateHz = 0.1 * Math.pow(40, block.params?.["13"] ?? 0.408);
            const effDur = pv.duration_secs * (0.1 + lenNorm * 0.9);
            const pdMs = Math.round(pdNorm * 250);
            const srLabel =
              pv.source_sample_rate && pv.source_sample_rate !== pv.sample_rate
                ? `${(pv.source_sample_rate / 1000).toFixed(1)}→${(pv.sample_rate / 1000).toFixed(0)} kHz`
                : `${(pv.sample_rate / 1000).toFixed(0)} kHz`;
            const chLabel = pv.channels >= 4 ? "4ch Stereo" : pv.channels === 2 ? "Stereo" : "Mono";
            const totalAxis = pv.duration_secs + pdNorm * 0.25;
            return `<div class="space-ir-card">
              <div class="space-ir-head">
                <div class="space-ir-title-wrap">
                  <span class="pill reverb">${pv.is_external ? "IR File" : "Built-In Space"}</span>
                  <span class="space-ir-name" title="${escapeHtml(block.file_path || pv.source_name)}">${escapeHtml(pv.source_name)}</span>
                  <span class="space-ir-meta" id="spaceIrLiveStats">${effDur.toFixed(2)} s · Pre ${pdMs} ms · ${chLabel} · ${srLabel}${revOn ? " · REV" : ""}${shimPct > 0 ? ` · Shimmer ${shimPct}%` : ""}${modPct > 0 ? ` · Mod ${modPct}% (${modRateHz.toFixed(2)} Hz)` : ""}</span>
                </div>
                <div class="space-ir-actions">
                  <button type="button" class="btn" id="prevCapBtn" style="padding:4px 8px" title="Previous reverb IR in folder">‹</button>
                  <button type="button" class="btn" id="nextCapBtn" style="padding:4px 8px" title="Next reverb IR in folder">›</button>
                  ${pv.is_external ? `<button type="button" class="btn" id="clearReverbIrBtn" style="padding:4px 9px;font-size:12px" title="Switch back to Built-In Spaces">Built-In Space</button>` : ""}
                  <button type="button" class="btn primary" id="browseIrBtn" style="padding:4px 10px;font-size:12px">Browse Reverb IRs…</button>
                </div>
              </div>
              <div class="space-ir-grid">
                <div class="space-ir-pane">
                  <div class="space-ir-canvas-wrap ${shimNorm > 0.01 ? "shimmer-on" : ""}" id="spaceIrSvgHost">
                    ${renderSpaceIrSvg(pv, pdNorm, lenNorm, revOn)}
                  </div>
                  <div class="space-ir-ruler" id="spaceIrRuler">
                    <span>0.0s</span>
                    <span>${(totalAxis * 0.25).toFixed(2)}s</span>
                    <span>${(totalAxis * 0.5).toFixed(2)}s</span>
                    <span>${(totalAxis * 0.75).toFixed(2)}s</span>
                    <span>${totalAxis.toFixed(2)}s</span>
                  </div>
                </div>
                <div class="space-ir-pane">
                  <div class="space-eq-wrap" id="spaceEqSvgHost">
                    <span class="space-eq-label">Wet EQ &amp; Damp</span>
                    ${renderSpaceEqSvg(lcNorm, hcNorm, lsNorm, hsNorm, pv.sample_rate)}
                  </div>
                  <div class="space-ir-ruler">
                    <span>20Hz</span>
                    <span>100Hz</span>
                    <span>1kHz</span>
                    <span>10kHz</span>
                    <span>20k</span>
                  </div>
                </div>
              </div>
            </div>`;
          })()
        : ""
    }

    ${
      isTapeEcho
        ? (() => {
            const info = formatTapeEchoStatus(block, s.rig.tempo_bpm);
            const tapBadge = findTapTempoBadge(s);
            const learningTap = s.midi_learn_target?.type === "tap_tempo";
            const beatMs = (60000 / Math.max(30, Math.min(260, s.rig.tempo_bpm || 120))).toFixed(1);
            return `<div style="display:flex;gap:8px;align-items:center;justify-content:space-between;margin-bottom:14px;padding:9px 12px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px;flex-wrap:wrap">
              <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
                <span class="tempo-led" style="--beat-ms:${beatMs}ms" aria-hidden="true"></span>
                <span class="pill delay" id="tapeSyncPill" style="opacity:${info.synced ? "1" : "0.75"}">${info.synced ? "Tempo Sync" : "Free Time"}</span>
                <span id="tapeSyncReadout" style="font-size:13px;font-weight:600;font-variant-numeric:tabular-nums">${escapeHtml(info.summary)}</span>
              </div>
              <div style="display:flex;gap:6px;align-items:center">
                <button type="button" class="btn primary" id="tapeTapBtn" style="padding:4px 10px;font-size:12px" title="Tap 4 times in rhythm to set quarter-note tempo">Tap Tempo</button>
                <button type="button" class="btn ${learningTap ? "warn-pill" : tapBadge ? "active-pill" : ""}" id="tapeMidiTapBtn" style="padding:4px 8px;font-size:12px" title="${tapBadge ? `MIDI Tap Tempo bound to ${escapeHtml(tapBadge)} · Click to re-learn` : "MIDI Learn a footswitch CC for 4-tap Tap Tempo"}">${learningTap ? "MIDI…" : tapBadge ? `M Tap (${escapeHtml(tapBadge)})` : "M Tap"}</button>
              </div>
            </div>`;
          })()
        : ""
    }

    ${
      isFileBlock
        ? `<div style="display:flex;gap:6px;align-items:center;margin-bottom:14px;padding:10px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px;flex-wrap:wrap">
            <span class="label-xs">${block.plugin_uid === "builtin:ir_cab" ? "Impulse Response (.wav)" : "NAM Capture (.nam)"}</span>
            <button type="button" class="btn" id="prevCapBtn" style="padding:5px 9px" title="Load previous ${block.plugin_uid === "builtin:nam" ? ".nam capture" : ".wav IR"} in folder">‹</button>
            <button type="button" class="btn" id="nextCapBtn" style="padding:5px 9px" title="Load next ${block.plugin_uid === "builtin:nam" ? ".nam capture" : ".wav IR"} in folder">›</button>
            <input type="text" class="input-field" id="slotFilePath" value="${escapeHtml(block.file_path || "")}" placeholder="${block.plugin_uid === "builtin:ir_cab" ? "irs/MyCab.wav (or paste path to import)" : "nam/MyAmp.nam (or paste path to import)"}" style="flex:1;min-width:min(220px,100%)" />
            <button type="button" class="btn" id="loadSlotFile">Load Path</button>
            <button type="button" class="btn primary" id="browseIrBtn">${block.plugin_uid === "builtin:nam" ? "Browse .nam Captures…" : "Browse .wav IRs…"}</button>
          </div>`
        : ""
    }

    <div class="section-bar">
      <span class="section-title">Parameters (${allParams.length})</span>
      <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
        ${
          vis.show_map_knobs && allParams.length > 0
            ? (() => {
                const customCount = Object.keys(customLabels).length;
                return `<button type="button" class="btn" id="mapKnobsBtn" style="padding:4px 9px;font-size:11px" title="Bulk rename & pin plugin parameter knobs">${customCount > 0 ? `Map Knobs (${customCount})` : "Map Knobs…"}</button>${
                  customCount > 0
                    ? `<button type="button" class="btn" id="clearKnobNamesBtn" style="padding:4px 9px;font-size:11px" title="Reset all custom knob names on this block back to plugin defaults">Reset Names</button>`
                    : ""
                }`;
              })()
            : ""
        }
        ${
          allParams.length > 8
            ? `<input type="search" class="input-field" id="paramFilter" value="${escapeHtml(paramQuery)}" placeholder="Filter ${allParams.length} params…" style="padding:4px 9px;font-size:12px;width:min(180px,100%)" />`
            : ""
        }
        ${
          allParams.length > 16 && !q
            ? `<button type="button" class="btn" id="toggleAllParams" style="padding:4px 9px;font-size:11px">${showAllParams ? `Show Pinned (${pinnedSet.size || 16})` : `Show All (${allParams.length})`}</button>`
            : ""
        }
      </div>
    </div>

    <div class="param-grid ${mode === "sliders" ? "sliders-mode" : ""}" id="paramGrid"></div>

    ${
      vis.show_slot_strip
        ? `<div class="strip-divider">
      <div class="section-bar" style="margin-top:0">
        <span class="section-title">Slot EQ &amp; Mix Strip</span>
        <div style="display:flex;gap:8px;flex-wrap:wrap">
          <button type="button" class="btn ${block.strip.eq_enabled ? "primary" : ""}" id="stripEqBtn" style="padding:4px 10px;font-size:12px">EQ: ${block.strip.eq_enabled ? "On" : "Off"}</button>
          <button type="button" class="btn ${block.strip.phase_l ? "warn-pill" : ""}" id="stripPhL" style="padding:4px 10px;font-size:12px">Phase L: ${block.strip.phase_l ? "Inv" : "Norm"}</button>
          <button type="button" class="btn ${block.strip.phase_r ? "warn-pill" : ""}" id="stripPhR" style="padding:4px 10px;font-size:12px">Phase R: ${block.strip.phase_r ? "Inv" : "Norm"}</button>
        </div>
      </div>
      <div class="param-grid ${mode === "sliders" ? "sliders-mode" : ""}" id="stripGrid"></div>
    </div>`
        : ""
    }
  `;

  // Populate plugin parameters
  const paramGrid = el.querySelector("#paramGrid") as HTMLElement;
  const splitModeLabels = ["Y-Split", "A/B Bal", "Crossover", "L / R"];
  if (visibleParams.length === 0) {
    paramGrid.innerHTML = `<div class="label-xs" style="grid-column:1/-1;padding:12px 0">No parameters match filter.</div>`;
  } else {
    for (const p of visibleParams) {
      // Skip Mode knob on Signal Splitter since it has dedicated mode pills above
      if (isSplitBlock && p.index === 0) continue;
      const liveVal = block.params[String(p.index)] ?? p.value;
      const customName = customLabels[String(p.index)] || "";
      const displayName = customName || p.name;
      const isPanParam = isMixBlock && (p.index === 1 || p.index === 3);
      const isHzUnit = (p.unit || "").toLowerCase().includes("hz");
      const commonTools = {
        pinned: pinnedSet.has(p.index),
        onTogglePin: () => {
          const next = new Set(pinnedSet);
          if (next.has(p.index)) next.delete(p.index);
          else next.add(p.index);
          apiPost("/api/chain/slot/pin", { slot, pinned_params: Array.from(next) });
        },
        onMidiLearn: () => {
          apiPost("/api/midi/learn/start", {
            target: { type: "slot_param", slot, param_index: p.index, min: 0.0, max: 1.0 },
          }).then(() => showToast(`MIDI Learn armed for ${displayName} — move pedal/CC…`, true));
        },
        onRenameLabel: (nextLabel: string) => {
          const trimmed = nextLabel.trim();
          block.param_labels = { ...(block.param_labels || {}) };
          if (trimmed) block.param_labels[String(p.index)] = trimmed;
          else delete block.param_labels[String(p.index)];
          renderBlockEditor(el, s);
          apiPost("/api/chain/slot/param-label", {
            slot,
            param_index: p.index,
            label: trimmed || null,
          });
        },
      };

      const isToggleKind = p.kind === "toggle" || p.is_toggle;
      const isChoiceKind = p.kind === "choice" && Array.isArray(p.value_strings) && p.value_strings.length >= 2;
      const initDisp = isRichDisplayString(p.display_value) ? p.display_value! : null;

      let ctrl: KnobElement;
      if (isToggleKind) {
        ctrl = createToggleControl({
          label: displayName,
          originalLabel: p.name,
          norm: liveVal,
          offLabel: p.value_strings?.[0] || "Off",
          onLabel: p.value_strings?.[1] || "On",
          mode,
          onChange: (n) => {
            block.params[String(p.index)] = n;
            if (isConvReverb && rt?.ir_preview && p.index === 7) {
              updateSpaceVisualizerLive(el, rt.ir_preview, block);
            }
            if (isTapeEcho && p.index === 5) {
              updateTapeEchoStatusLive(el, block, s.rig.tempo_bpm);
            }
            sendParamThrottled(slot, p.index, n);
          },
          ...commonTools,
        });
      } else if (isChoiceKind) {
        ctrl = createChoiceControl({
          label: displayName,
          originalLabel: p.name,
          norm: liveVal,
          options: p.value_strings!,
          norms: p.value_norms,
          mode,
          onChange: (n) => {
            block.params[String(p.index)] = n;
            if (isConvReverb && rt?.ir_preview && p.index === 7) {
              updateSpaceVisualizerLive(el, rt.ir_preview, block);
            }
            if (isTapeEcho && p.index === 6) {
              updateTapeEchoStatusLive(el, block, s.rig.tempo_bpm);
            }
            sendParamThrottled(slot, p.index, n);
          },
          ...commonTools,
        });
      } else {
        let lastRichDisp = initDisp;
        ctrl = createKnobControl({
          label: displayName,
          originalLabel: p.name,
          norm: liveVal,
          defaultNorm: p.default_value,
          formatValue: (n) => {
            if (isSplitBlock && p.index === 0) return splitModeLabels[Math.round(n * 3)] || "Y-Split";
            if (isConvReverb && p.index === 4) {
              return `${Math.round(20 * Math.pow(50, n))} Hz`;
            }
            if (isConvReverb && p.index === 5) {
              const hz = 1000 * Math.pow(20, n);
              return hz >= 1000 ? `${(hz / 1000).toFixed(1)} kHz` : `${Math.round(hz)} Hz`;
            }
            if (isConvReverb && p.index === 13) {
              return `${(0.1 * Math.pow(40, n)).toFixed(2)} Hz`;
            }
            if (isPanParam) {
              const pan = Math.round((n * 2 - 1) * 100);
              return pan === 0 ? "C" : pan < 0 ? `L${-pan}` : `R${pan}`;
            }
            if (lastRichDisp && Math.abs(n - liveVal) < 1e-4) return lastRichDisp;
            const scaled = p.min + (p.max - p.min) * n;
            const num = Math.abs(p.max - p.min) >= 50 ? Math.round(scaled).toString() : scaled.toFixed(1);
            return p.unit ? `${num} ${p.unit}` : `${Math.round(n * 100)} %`;
          },
          parseValue:
            isConvReverb && (p.index === 4 || p.index === 5 || p.index === 13)
              ? (raw: string): number | null => {
                  const m = raw.trim().toLowerCase().match(/^([+-]?\d*\.?\d+)\s*(k)?/);
                  if (!m) return null;
                  let hz = parseFloat(m[1]);
                  if (!Number.isFinite(hz) || hz <= 0) return null;
                  if (m[2] === "k") hz *= 1000;
                  const [minHz, ratio] =
                    p.index === 4 ? [20, 50] : p.index === 5 ? [1000, 20] : [0.1, 40];
                  return Math.max(0, Math.min(1, Math.log(hz / minHz) / Math.log(ratio)));
                }
              : isPanParam
                ? parsePan
                : p.unit
                  ? parseLinear(p.min, p.max, isHzUnit)
                  : parsePercent,
          mode,
          onChange: (n) => {
            lastRichDisp = null;
            block.params[String(p.index)] = n;
            if (
              isConvReverb &&
              rt?.ir_preview &&
              (p.index === 2 ||
                p.index === 3 ||
                p.index === 4 ||
                p.index === 5 ||
                p.index === 9 ||
                p.index === 10 ||
                p.index === 11 ||
                p.index === 12 ||
                p.index === 13)
            ) {
              updateSpaceVisualizerLive(el, rt.ir_preview, block);
            }
            if (isTapeEcho && p.index === 0) {
              updateTapeEchoStatusLive(el, block, s.rig.tempo_bpm);
            }
            sendParamThrottled(slot, p.index, n);
          },
          ...commonTools,
        });
        if (isTapeEcho && p.index === 0) {
          ctrl.dataset.tapeTimeCtrl = "1";
          if ((block.params?.["5"] ?? 0) >= 0.5) ctrl.style.opacity = "0.48";
        }
      }
      ctrl.dataset.paramSlot = String(slot);
      ctrl.dataset.paramIndex = String(p.index);
      paramGrid.appendChild(ctrl);
    }
  }

  // Populate Slot EQ & Mix Strip knobs (when visible in active UI profile)
  const strip = { ...block.strip };
  const stripGrid = el.querySelector<HTMLElement>("#stripGrid");
  const pushStrip = () => sendStripThrottled(slot, strip);
  if (stripGrid) {
    stripGrid.appendChild(createKnobControl({
      label: "Mix",
      norm: strip.mix,
      defaultNorm: 1.0,
      formatValue: (n) => `${Math.round(n * 100)} %`,
      parseValue: parsePercent,
      mode,
      onChange: (n) => { strip.mix = n; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "Level",
      norm: (strip.level_db + 24) / 36,
      defaultNorm: 24 / 36,
      formatValue: (n) => `${(-24 + n * 36).toFixed(1)} dB`,
      parseValue: parseLinear(-24, 12),
      mode,
      onChange: (n) => { strip.level_db = -24 + n * 36; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "Low Cut",
      norm: (strip.low_cut_hz - 20) / 480,
      defaultNorm: 0,
      formatValue: (n) => `${Math.round(20 + n * 480)} Hz`,
      parseValue: parseLinear(20, 500, true),
      mode,
      onChange: (n) => { strip.low_cut_hz = 20 + n * 480; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "High Cut",
      norm: (strip.high_cut_hz - 1500) / 18500,
      defaultNorm: 1,
      formatValue: (n) => `${Math.round(1500 + n * 18500)} Hz`,
      parseValue: parseLinear(1500, 20000, true),
      mode,
      onChange: (n) => { strip.high_cut_hz = 1500 + n * 18500; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "Mid Freq",
      norm: (strip.mid_freq_hz - 100) / 7900,
      defaultNorm: 700 / 7900,
      formatValue: (n) => `${Math.round(100 + n * 7900)} Hz`,
      parseValue: parseLinear(100, 8000, true),
      mode,
      onChange: (n) => { strip.mid_freq_hz = 100 + n * 7900; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "Mid Gain",
      norm: (strip.mid_gain_db + 12) / 24,
      defaultNorm: 0.5,
      formatValue: (n) => `${(-12 + n * 24).toFixed(1)} dB`,
      parseValue: parseLinear(-12, 12),
      mode,
      onChange: (n) => { strip.mid_gain_db = -12 + n * 24; pushStrip(); },
    }));
    stripGrid.appendChild(createKnobControl({
      label: "Mid Q",
      norm: (strip.mid_q - 0.3) / 5.7,
      defaultNorm: 0.4 / 5.7,
      formatValue: (n) => (0.3 + n * 5.7).toFixed(2),
      parseValue: parseLinear(0.3, 6.0),
      mode,
      onChange: (n) => { strip.mid_q = 0.3 + n * 5.7; pushStrip(); },
    }));
  }

  // Wire block editor buttons
  el.querySelectorAll<HTMLButtonElement>("#laneSeg button").forEach((b) => {
    b.addEventListener("click", () => {
      const lane = parseInt(b.dataset.lane!, 10);
      block.lane = lane;
      render();
      apiPost("/api/chain/slot/lane", { slot, lane });
    });
  });
  el.querySelectorAll<HTMLButtonElement>("#splitModeSeg button").forEach((b) => {
    b.addEventListener("click", () => {
      const norm = parseInt(b.dataset.sm!, 10) / 3;
      block.params["0"] = norm;
      render();
      apiPost("/api/chain/slot/param", { slot, param_index: 0, value: norm });
    });
  });
  el.querySelector("#openGuiBtn")?.addEventListener("click", () => {
    apiPost("/api/chain/slot/gui", { slot }).then(() => showToast(`Opened ${dispName} window`, true));
  });
  if (!isSplitBlock && !isMixBlock) {
    el.querySelector("#renameBlockBtn")?.addEventListener("click", () => promptRenameSlot(slot, block));
    el.querySelector("#edBlockTitle")?.addEventListener("click", () => promptRenameSlot(slot, block));
    el.querySelector("#edBlockIcon")?.addEventListener("click", () => promptRenameSlot(slot, block));
  }
  el.querySelector("#moveLeftBtn")?.addEventListener("click", () => {
    if (slot > 0) {
      selected = { kind: "slot", slot: slot - 1 };
      apiPost("/api/chain/slot/move", { from: slot, to: slot - 1 });
    }
  });
  el.querySelector("#moveRightBtn")?.addEventListener("click", () => {
    if (slot < maxSlotIdx) {
      selected = { kind: "slot", slot: slot + 1 };
      apiPost("/api/chain/slot/move", { from: slot, to: slot + 1 });
    }
  });
  el.querySelector("#insertBeforeBtn")?.addEventListener("click", () => {
    insertSlotAt(slot, inSplit ? block.lane : undefined, true);
  });
  el.querySelector("#insertAfterBtn")?.addEventListener("click", () => {
    insertSlotAt(slot + 1, inSplit ? block.lane : undefined, false);
  });
  el.querySelector("#blockPresetsBtn")?.addEventListener("click", () => openBlockPresetsForSlot(slot));
  el.querySelector("#changeBlockBtn")?.addEventListener("click", () => openPluginPicker(slot, () => refresh(), block.lane, s.config.recent_plugins || []));
  el.querySelector("#removeBlockBtn")?.addEventListener("click", () => apiPost("/api/chain/slot/remove", { slot }));
  el.querySelector("#deleteSlotBtn")?.addEventListener("click", () => deleteSlot(slot));
  el.querySelector("#slotMeterStrip")?.addEventListener("click", () => {
    resetSlotMeterPeaks();
  });
  el.querySelector("#slotUnityBtn")?.addEventListener("click", () => {
    const sm = lastTelemetry?.slot_meters?.[slot];
    if (!sm || sm.in_rms_db <= -55 || sm.out_rms_db <= -55) {
      showToast("Play your guitar or a DI loop while clicking Unity Match", false);
      return;
    }
    const delta = sm.in_rms_db - sm.out_rms_db;
    const rawNext = strip.level_db + delta;
    const clamped = Math.max(-24, Math.min(12, Math.round(rawNext * 10) / 10));
    const wasClamped = rawNext > 12.05 || rawNext < -24.05;
    strip.level_db = clamped;
    apiPost("/api/chain/slot/strip", { slot, strip }).then(() => {
      const sign = clamped >= 0 ? "+" : "";
      const dSign = delta >= 0 ? "+" : "";
      showToast(
        `Unity matched: Trim ${sign}${clamped.toFixed(1)} dB (${dSign}${delta.toFixed(1)} dB${wasClamped ? ", clamped" : ""})`,
        true,
      );
    });
  });

  el.querySelector("#toggleSlotBtn")?.addEventListener("click", () => {
    const nextEnabled = !block.enabled;
    block.enabled = nextEnabled;
    render();
    apiPost("/api/chain/slot/bypass", { slot, enabled: nextEnabled });
  });

  el.querySelector<HTMLSelectElement>("#presetSel")?.addEventListener("change", (e) => {
    const sel = e.target as HTMLSelectElement;
    if (!sel.value) return;
    const preset_number = parseInt(sel.value, 10);
    const preset_name = sel.options[sel.selectedIndex]?.text || null;
    apiPost("/api/chain/slot/preset", { slot, preset_number, preset_name });
  });

  el.querySelector<HTMLInputElement>("#paramFilter")?.addEventListener("input", (e) => {
    const sx = window.scrollX;
    const sy = window.scrollY;
    paramQuery = (e.target as HTMLInputElement).value;
    renderBlockEditor(el, s);
    const inp = el.querySelector<HTMLInputElement>("#paramFilter");
    if (inp) {
      inp.focus({ preventScroll: true });
      inp.setSelectionRange(inp.value.length, inp.value.length);
    }
    if (window.scrollX !== sx || window.scrollY !== sy) window.scrollTo(sx, sy);
  });

  el.querySelector("#toggleAllParams")?.addEventListener("click", () => {
    const sx = window.scrollX;
    const sy = window.scrollY;
    showAllParams = !showAllParams;
    renderBlockEditor(el, s);
    if (window.scrollX !== sx || window.scrollY !== sy) window.scrollTo(sx, sy);
  });

  el.querySelector("#mapKnobsBtn")?.addEventListener("click", () => {
    openKnobMapModal(slot, block, allParams, () => refresh(), s.config.plugin_param_overrides?.[block.plugin_uid]);
  });

  el.querySelector("#tapeTapBtn")?.addEventListener("click", () => {
    triggerTapTempo();
  });

  el.querySelector("#tapeMidiTapBtn")?.addEventListener("click", () => {
    apiPost("/api/midi/learn/start", { target: { type: "tap_tempo" } })
      .then(() => showToast("MIDI Learn armed — press a MIDI footswitch to assign Tap Tempo (Esc to cancel)…", true))
      .catch(() => {});
  });

  el.querySelector("#clearKnobNamesBtn")?.addEventListener("click", () => {
    block.param_labels = {};
    renderBlockEditor(el, s);
    apiPost("/api/chain/slot/param-labels", { slot, param_labels: {} }).then(() =>
      showToast("Reset custom knob names (Undo to restore)", true),
    );
  });

  el.querySelector("#stripEqBtn")?.addEventListener("click", () => {
    strip.eq_enabled = !strip.eq_enabled;
    apiPost("/api/chain/slot/strip", { slot, strip });
  });
  el.querySelector("#stripPhL")?.addEventListener("click", () => {
    strip.phase_l = !strip.phase_l;
    apiPost("/api/chain/slot/strip", { slot, strip });
  });
  el.querySelector("#stripPhR")?.addEventListener("click", () => {
    strip.phase_r = !strip.phase_r;
    apiPost("/api/chain/slot/strip", { slot, strip });
  });

  const capKind: CaptureKind =
    block.plugin_uid === "builtin:nam"
      ? "nam"
      : block.plugin_uid === "builtin:conv_reverb"
        ? "reverb"
        : "wav";
  el.querySelector("#prevCapBtn")?.addEventListener("click", () => {
    stepSlotCapture(slot, capKind, block.file_path || null, -1);
  });
  el.querySelector("#nextCapBtn")?.addEventListener("click", () => {
    stepSlotCapture(slot, capKind, block.file_path || null, 1);
  });
  el.querySelector("#clearReverbIrBtn")?.addEventListener("click", () => {
    apiPost("/api/chain/slot/file", { slot, path: "" }).then(() =>
      showToast("Switched to Built-In Space", true),
    );
  });
  el.querySelector("#loadSlotFile")?.addEventListener("click", () => {
    const path = (el.querySelector("#slotFilePath") as HTMLInputElement)?.value.trim();
    if (path) apiPost("/api/chain/slot/file", { slot, path }).then(() => showToast("Loaded audio file", true));
  });
  el.querySelector("#browseIrBtn")?.addEventListener("click", () => {
    delete captureListCache[capKind];
    openCaptureBrowserModal(slot, capKind, block.file_path || null);
  });
}

function wireHeaderEvents(s: FullStateDto) {
  if (openPop === "cpu" && lastTelemetry) {
    updateCpuProfilerDom(lastTelemetry);
  }
  const togglePop = (name: typeof openPop) => {
    setOpenPop(openPop === name ? null : name);
    render();
  };

  document.getElementById("metersPopBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    togglePop("meters");
  });
  for (const ledId of ["clipInLed", "clipOutLed"]) {
    document.getElementById(ledId)?.addEventListener("click", (e) => {
      if (meterState.in.clipped || meterState.out.clipped) {
        e.stopPropagation();
        resetMeterPeaks();
      }
    });
  }
  document.getElementById("resetMeterPeaksBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    resetMeterPeaks();
  });
  document.getElementById("popDisableMetersBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleMetersEnabled();
  });
  document.getElementById("toggleMetersBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleMetersEnabled();
  });
  document.getElementById("lanMetersBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    toggleMetersEnabled();
  });
  for (const id of ["mpInLClip", "mpInRClip", "mpOutLClip", "mpOutRClip"]) {
    document.getElementById(id)?.addEventListener("click", (e) => {
      e.stopPropagation();
      resetMeterPeaks();
    });
  }

  document.getElementById("cpuStatBtn")?.addEventListener("click", (e) => {
    e.stopPropagation();
    togglePop("cpu");
  });

  document.getElementById("trimEmptySlotsBtn")?.addEventListener("click", async () => {
    // Track which occupied slot was selected so selection stays on the same block after compacting
    let remappedSlot: number | null = null;
    if (selected.kind === "slot" && s.rig.slots[selected.slot]) {
      remappedSlot = s.rig.slots.slice(0, selected.slot).filter((x) => x !== null).length;
    }
    const res = await apiPost<{ ok: boolean; removed: number; slot_count: number }>("/api/chain/compact", {});
    if (selected.kind === "slot") {
      if (remappedSlot !== null) {
        selected = { kind: "slot", slot: remappedSlot };
      } else if (selected.slot >= res.slot_count) {
        selected = { kind: "slot", slot: Math.max(0, res.slot_count - 1) };
      }
    }
    if (res.removed > 0) {
      showToast(`Trimmed ${res.removed} empty slot${res.removed === 1 ? "" : "s"} (Undo to restore)`, true);
    }
  });

  const openRigRename = () => {
    openPop = null;
    openRenameRigModal(
      s.rig.name,
      s.rig.color,
      (name, color, clear_spillover) =>
        apiPost("/api/rigs/rename", { id: s.rig.id, name, color, clear_spillover }).then(() => undefined),
      !!s.rig.clear_spillover,
    );
  };

  document.getElementById("prevRig")?.addEventListener("click", () =>
    runGuardedRigSwitch("/api/rigs/step", { delta: -1 }, "switching to the previous rig"),
  );
  document.getElementById("nextRig")?.addEventListener("click", () =>
    runGuardedRigSwitch("/api/rigs/step", { delta: 1 }, "switching to the next rig"),
  );
  document.getElementById("performNavLink")?.addEventListener("click", () => {
    allowUnloadWithoutPrompt = true;
  });
  document.getElementById("draftBannerSave")?.addEventListener("click", () => {
    apiPost("/api/rigs/save", {});
  });
  document.getElementById("draftBannerDiscard")?.addEventListener("click", () => {
    openConfirmModal(
      "Discard Autosaved Draft",
      `Discard unsaved edits in "${s.rig.name}" and revert to the last saved version?`,
      { confirmText: "Discard & Revert", danger: true },
      () => apiPost("/api/rigs/discard-draft", { revert: true }).then(() => undefined),
    );
  });
  document.getElementById("draftBannerDismiss")?.addEventListener("click", () => {
    dismissedDraftBannerRigId = s.rig.id;
    render();
  });

  // Single click opens Rigs & Setlists drawer; double-click or press-and-hold opens Rename & Color dialog
  const openDrawerBtn = document.getElementById("openDrawer");
  if (openDrawerBtn) {
    let clickTimer: number | null = null;
    let holdTimer: number | null = null;
    let holdTriggered = false;
    let startX = 0;
    let startY = 0;

    const clearHold = () => {
      if (holdTimer !== null) {
        window.clearTimeout(holdTimer);
        holdTimer = null;
      }
    };

    openDrawerBtn.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 0) return;
      holdTriggered = false;
      startX = ev.clientX;
      startY = ev.clientY;
      clearHold();
      holdTimer = window.setTimeout(() => {
        holdTimer = null;
        holdTriggered = true;
        if (clickTimer !== null) {
          window.clearTimeout(clickTimer);
          clickTimer = null;
        }
        openRigRename();
      }, 450);
    });
    openDrawerBtn.addEventListener("pointermove", (ev) => {
      if (holdTimer !== null && Math.hypot(ev.clientX - startX, ev.clientY - startY) > 8) {
        clearHold();
      }
    });
    openDrawerBtn.addEventListener("pointerup", clearHold);
    openDrawerBtn.addEventListener("pointercancel", clearHold);
    openDrawerBtn.addEventListener("pointerleave", clearHold);

    openDrawerBtn.addEventListener("click", () => {
      if (holdTriggered) {
        holdTriggered = false;
        return;
      }
      if (clickTimer !== null) {
        window.clearTimeout(clickTimer);
        clickTimer = null;
        openRigRename();
        return;
      }
      clickTimer = window.setTimeout(() => {
        clickTimer = null;
        drawerOpen = true;
        openPop = null;
        render();
      }, 220);
    });
  }

  document.getElementById("histBtn")?.addEventListener("click", (e) => { e.stopPropagation(); togglePop("history"); });
  document.getElementById("rigMenuBtn")?.addEventListener("click", (e) => { e.stopPropagation(); togglePop("rigMenu"); });
  document.getElementById("tempoBtn")?.addEventListener("click", (e) => { e.stopPropagation(); togglePop("tempo"); });
  document.getElementById("lanBtn")?.addEventListener("click", (e) => { e.stopPropagation(); togglePop("lan"); });
  document.getElementById("appMenuBtn")?.addEventListener("click", (e) => { e.stopPropagation(); togglePop("appMenu"); });
  document.getElementById("uiModeQuickBtn")?.addEventListener("click", () => {
    switchUiMode(activeUiMode() === "simple" ? "advanced" : "simple");
  });
  document.getElementById("uiModeQuickBtn")?.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openUiLayoutModal(s, () => refresh());
  });
  document.querySelectorAll<HTMLButtonElement>("#menuUiModeSeg [data-uimode]").forEach((btn) => {
    btn.addEventListener("click", () => {
      switchUiMode(btn.dataset.uimode === "simple" ? "simple" : "advanced");
    });
  });
  document.getElementById("uiLayoutBtn")?.addEventListener("click", () => {
    setOpenPop(null);
    render();
    openUiLayoutModal(s, () => refresh());
  });

  document.querySelectorAll<HTMLButtonElement>("[data-jump]").forEach((b) => {
    b.addEventListener("click", () => {
      openPop = null;
      apiPost("/api/history/jump", { index: parseInt(b.dataset.jump!, 10) });
    });
  });

  document.getElementById("undoBtn")?.addEventListener("click", () => apiPost("/api/history/undo"));
  document.getElementById("redoBtn")?.addEventListener("click", () => apiPost("/api/history/redo"));
  document.getElementById("compareBtn")?.addEventListener("click", () => apiPost("/api/history/compare"));
  document.getElementById("saveRig")?.addEventListener("click", () => apiPost("/api/rigs/save"));
  document.getElementById("saveRigAs")?.addEventListener("click", () => {
    openPromptModal(
      "Save Rig As",
      { label: "New rig name", defaultValue: `${s.rig.name} Copy`, confirmText: "Save Rig" },
      (name) => apiPost("/api/rigs/save-as", { name }).then(() => undefined),
    );
  });

  document.getElementById("actDiscardDraft")?.addEventListener("click", () => {
    openPop = null;
    render();
    openConfirmModal(
      "Revert to Saved Rig",
      `Discard unsaved edits and autosaved draft for "${s.rig.name}"?`,
      { confirmText: "Revert to Saved", danger: true },
      () => apiPost("/api/rigs/discard-draft", { revert: true }).then(() => undefined),
    );
  });
  document.getElementById("actNewRig")?.addEventListener("click", () => {
    openPop = null;
    render();
    runGuardedNewRig();
  });
  document.getElementById("actRenameRig")?.addEventListener("click", () => {
    openPop = null;
    render();
    openRigRename();
  });
  document.getElementById("actExportRig")?.addEventListener("click", () => {
    openPop = null;
    const blob = new Blob([JSON.stringify(s.rig, null, 2)], { type: "application/json" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = `${s.rig.name.replace(/[^a-z0-9_-]+/gi, "_")}.rig.json`;
    a.click();
  });
  document.getElementById("actImportRig")?.addEventListener("click", () => {
    openPop = null;
    (document.getElementById("importRigFile") as HTMLInputElement)?.click();
  });
  document.getElementById("importRigFile")?.addEventListener("change", async (e) => {
    const inp = e.target as HTMLInputElement;
    const file = inp.files?.[0];
    if (!file) return;
    const txt = await file.text();
    inp.value = "";
    let parsed: unknown;
    try {
      parsed = JSON.parse(txt);
    } catch {
      showToast("Invalid rig JSON file", false);
      return;
    }
    guardUnsavedNavigation("Import", `importing "${file.name}"`, (discardCurrentDraft) =>
      apiPost(
        `/api/rigs/import${discardCurrentDraft ? "?discard_current_draft=true" : ""}`,
        parsed,
      ).then(() => undefined),
    );
  });
  document.getElementById("actSyncModal")?.addEventListener("click", () => {
    setOpenPop(null);
    render();
    openSyncModal(s, () => refresh());
  });
  document.getElementById("menuSyncBtn")?.addEventListener("click", () => {
    setOpenPop(null);
    render();
    openSyncModal(s, () => refresh());
  });
  document.getElementById("actDeleteRig")?.addEventListener("click", () => {
    openPop = null;
    render();
    openConfirmModal(
      "Delete Rig",
      `Delete rig "${s.rig.name}"? This cannot be undone.`,
      { confirmText: "Delete", danger: true },
      () => apiPost("/api/rigs/delete", { id: s.rig.id }).then(() => undefined),
    );
  });

  document.getElementById("assignBtn")?.addEventListener("click", () => {
    if (openPop) { setOpenPop(null); render(); }
    openAssignModal(s);
  });
  document.getElementById("settingsBtn")?.addEventListener("click", () => {
    if (openPop) { setOpenPop(null); render(); }
    openAudioSettingsModal(s);
  });
  document.getElementById("eqBtn")?.addEventListener("click", () => {
    if (openPop) { setOpenPop(null); render(); }
    openGlobalEqModal(s);
  });
  const tunerBtn = document.getElementById("tunerBtn");
  tunerBtn?.addEventListener("click", () => {
    if (state?.midi_learn_target?.type === "tuner_toggle") {
      apiPost("/api/midi/learn/cancel", {}).then(() => showToast("MIDI Learn cancelled", true)).catch(() => {});
      return;
    }
    tuner.toggle();
    render();
  });
  tunerBtn?.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    if (state?.midi_learn_target?.type === "tuner_toggle") {
      apiPost("/api/midi/learn/cancel", {}).then(() => showToast("MIDI Learn cancelled", true)).catch(() => {});
      return;
    }
    apiPost("/api/midi/learn/start", { target: { type: "tuner_toggle" } })
      .then(() => showToast("MIDI Learn armed — press a MIDI switch to toggle Tuner (Esc to cancel)…", true))
      .catch(() => {});
  });

  // Tap Tempo & MIDI Learn Tap Tempo
  document.getElementById("tempoBtn")?.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    apiPost("/api/midi/learn/start", { target: { type: "tap_tempo" } })
      .then(() => showToast("MIDI Learn armed — press a MIDI CC switch for Tap Tempo (Esc to cancel)…", true))
      .catch(() => {});
  });
  document.getElementById("tempoMidiLearnBtn")?.addEventListener("click", () => {
    apiPost("/api/midi/learn/start", { target: { type: "tap_tempo" } })
      .then(() => showToast("MIDI Learn armed — press a MIDI CC switch for Tap Tempo (Esc to cancel)…", true))
      .catch(() => {});
  });
  document.getElementById("tapPad")?.addEventListener("click", () => {
    triggerTapTempo();
  });
  document.getElementById("bpmDec")?.addEventListener("click", () => apiPost("/api/rigs/tempo", { bpm: s.rig.tempo_bpm - 1 }));
  document.getElementById("bpmInc")?.addEventListener("click", () => apiPost("/api/rigs/tempo", { bpm: s.rig.tempo_bpm + 1 }));
  document.getElementById("bpmInput")?.addEventListener("change", (e) => {
    apiPost("/api/rigs/tempo", { bpm: parseFloat((e.target as HTMLInputElement).value) || 120 });
  });

  document.getElementById("copyLanUrl")?.addEventListener("click", () => {
    navigator.clipboard?.writeText(s.lan.perform_url);
    showToast("Copied Perform LAN URL", true);
  });

  document.getElementById("lanRestartAudioBtn")?.addEventListener("click", async () => {
    setOpenPop(null);
    render();
    showToast("Restarting audio engine…", true);
    await restartAudioEngine().catch(() => {});
  });

  document.getElementById("lanRestartAppBtn")?.addEventListener("click", () => {
    setOpenPop(null);
    render();
    openConfirmModal(
      "Restart RigFoundry",
      "Restart the RigFoundry server/app cleanly? Audio will pause briefly while it reconnects.",
      { confirmText: "Restart", danger: true },
      () => restartRigFoundry(),
    );
  });

  const toggleTest = () => {
    if (!s.test_tone) {
      if (s.test_wav_path) {
        apiPost("/api/audio/test-tone", { active: true });
      } else if (s.recent_di_wavs && s.recent_di_wavs.length > 0) {
        apiPost("/api/audio/test-tone", { wav_path: s.recent_di_wavs[0].path, active: true });
      } else {
        openDiWavModal(s);
      }
      return;
    }
    apiPost("/api/audio/test-tone", { active: false });
  };
  const changeDiLoop = (e: Event) => {
    const val = (e.target as HTMLSelectElement).value;
    if (val === "__set_default__") {
      if (s.test_wav_path) {
        apiPost("/api/rigs/default-di", { default_di_wav: s.test_wav_path });
      }
      render();
      return;
    }
    if (val === "__clear_default__") {
      apiPost("/api/rigs/default-di", { default_di_wav: null });
      render();
      return;
    }
    if (!val || val === "__browse__") {
      openDiWavModal(s);
      render();
      return;
    }
    apiPost("/api/audio/test-tone", { wav_path: val, active: true });
  };
  const renameCurrentDi = () => {
    if (!s.test_wav_path) return;
    const currentPath = s.test_wav_path;
    const currentName = s.test_wav_name || "";
    openPromptModal(
      "Rename DI Loop",
      {
        label: "Give this recorded DI loop a memorable name",
        defaultValue: currentName,
        placeholder: "e.g. Clean Strat Chords 110bpm",
        confirmText: "Rename",
      },
      async (nextName) => {
        await renameDiFile(currentPath, nextName);
      },
    );
  };
  const toggleRecDi = async () => {
    if (s.di_recording) {
      try {
        const res = await apiPost<{ ok: boolean; path?: string; name?: string }>("/api/audio/di-record/stop", {});
        if (res.path) {
          const savedPath = res.path;
          const defaultName = res.name || "";
          openPromptModal(
            "Name Recorded DI Loop",
            {
              label: "Name what you played (Cancel to keep default timestamp)",
              defaultValue: defaultName,
              placeholder: "e.g. Clean Strat Chords 110bpm",
              confirmText: "Save Name",
            },
            async (nextName) => {
              const trimmed = nextName.trim();
              if (trimmed && trimmed !== defaultName) {
                await renameDiFile(savedPath, trimmed);
              }
            },
          );
        }
      } catch {
        // toast shown by apiPost
      }
    } else {
      apiPost("/api/audio/di-record/start", {});
    }
  };
  document.getElementById("toggleTestTone")?.addEventListener("click", toggleTest);
  document.getElementById("quickTestTone")?.addEventListener("click", toggleTest);
  document.getElementById("quickTestStyle")?.addEventListener("change", changeDiLoop);
  document.getElementById("lanTestStyle")?.addEventListener("change", changeDiLoop);
  document.getElementById("quickRenameDiBtn")?.addEventListener("click", renameCurrentDi);
  document.getElementById("lanRenameDiBtn")?.addEventListener("click", renameCurrentDi);
  document.getElementById("quickLoadWavBtn")?.addEventListener("click", () => openDiWavModal(s));
  document.getElementById("lanLoadWavBtn")?.addEventListener("click", () => openDiWavModal(s));
  document.getElementById("quickRecDiBtn")?.addEventListener("click", toggleRecDi);
  document.getElementById("lanRecDiBtn")?.addEventListener("click", toggleRecDi);

  document.querySelectorAll<HTMLButtonElement>("#ctrlSeg button").forEach((b) => {
    b.addEventListener("click", () => {
      ctrlMode = b.dataset.cm as typeof ctrlMode;
      render();
    });
  });

  document.getElementById("themeBtn")?.addEventListener("click", () => {
    const order = ["dark", "contrast", "sunlight"];
    const next = order[(order.indexOf(s.config.theme || "dark") + 1) % order.length];
    apiPost("/api/config/theme", { theme: next });
  });

  // Drawer events
  document.getElementById("drawerScrim")?.addEventListener("click", () => { drawerOpen = false; render(); });
  document.getElementById("closeDrawer")?.addEventListener("click", () => { drawerOpen = false; render(); });
  document.getElementById("drawerNewRig")?.addEventListener("click", () => {
    drawerOpen = false;
    render();
    runGuardedNewRig();
  });
  document.getElementById("setlistSel")?.addEventListener("change", (e) => {
    const v = (e.target as HTMLSelectElement).value;
    apiPost("/api/setlists/select", { id: v || null });
  });
  document.getElementById("manageSetlistsBtn")?.addEventListener("click", () => {
    drawerOpen = false;
    render();
    openSetlistManagerModal(s);
  });
  document.getElementById("rigSearch")?.addEventListener("input", (e) => {
    const q = (e.target as HTMLInputElement).value.toLowerCase();
    document.querySelectorAll<HTMLElement>("#rigListEl .rig-row").forEach((row) => {
      row.style.display = row.textContent?.toLowerCase().includes(q) ? "" : "none";
    });
  });
  document.querySelectorAll<HTMLElement>("[data-rig-id]").forEach((row) => {
    row.addEventListener("click", () => {
      const targetId = row.dataset.rigId!;
      drawerOpen = false;
      render();
      if (targetId === s.rig.id) return;
      const targetName = s.rigs.find((r) => r.id === targetId)?.name;
      runGuardedRigSwitch(
        "/api/rigs/load",
        { id: targetId },
        targetName ? `switching to "${targetName}"` : "switching to another rig",
      );
    });
  });
}

// Global click outside popover & keyboard shortcuts
document.addEventListener("pointerdown", (e) => {
  if (activeSlotCtxMenu && !(e.target as HTMLElement).closest("#slotCtxMenu")) {
    closeSlotContextMenu();
  }
});
document.addEventListener("click", (e) => {
  if (openPop && !(e.target as HTMLElement).closest(".pop-wrap")) {
    setOpenPop(null);
    render();
  }
});

document.addEventListener("keydown", (e) => {
  if ((e.target as HTMLElement)?.matches("input, textarea, select, [contenteditable='true']")) return;
  if (document.querySelector(".modal-backdrop")) {
    if (e.key === "Escape") {
      const topClose = document.querySelector<HTMLButtonElement>(".modal-backdrop:last-of-type [data-close]");
      topClose?.click();
    }
    return;
  }
  const mod = (e.metaKey || e.ctrlKey) && !e.altKey;
  const keyLow = e.key.toLowerCase();

  if (e.key === "Escape") {
    if (activeSlotCtxMenu) { closeSlotContextMenu(); return; }
    if (state?.midi_learn_target) {
      apiPost("/api/midi/learn/cancel", {}).then(() => showToast("MIDI Learn cancelled", true)).catch(() => {});
      return;
    }
    if (tuner.isOpen()) { tuner.close(); render(); return; }
    if (drawerOpen || openPop) { drawerOpen = false; setOpenPop(null); render(); }
  } else if (mod && keyLow === "s") {
    e.preventDefault();
    apiPost("/api/rigs/save", {});
  } else if (mod && keyLow === "z") {
    e.preventDefault();
    apiPost(e.shiftKey ? "/api/history/redo" : "/api/history/undo");
  } else if (mod && keyLow === "c") {
    const selText = window.getSelection()?.toString().trim();
    if (selText || selected.kind !== "slot" || !state) return;
    const blk = state.rig.slots[selected.slot];
    if (!blk || blk.plugin_uid === "builtin:split" || blk.plugin_uid === "builtin:mix") return;
    e.preventDefault();
    apiPost<{ ok: boolean; name: string }>("/api/chain/slot/copy", { slot: selected.slot })
      .then((res) => showToast(`Copied ${res.name} (⌘/Ctrl+V to paste)`, true))
      .catch(() => {});
  } else if (mod && keyLow === "v") {
    if (selected.kind !== "slot" || !state || !state.clipboard_plugin_uid) return;
    const blk = state.rig.slots[selected.slot];
    if (blk && (blk.plugin_uid === "builtin:split" || blk.plugin_uid === "builtin:mix")) return;
    const insertAfter = e.shiftKey && !!blk;
    if (insertAfter && state.rig.slots.length >= 32) return;
    e.preventDefault();
    apiPost<{ ok: boolean; slot: number; name: string; mode: string }>("/api/chain/slot/paste", {
      slot: selected.slot,
      insert_after: insertAfter,
    })
      .then((res) => {
        selected = { kind: "slot", slot: res.slot };
        const msg =
          res.mode === "settings"
            ? `Pasted settings to ${res.name}`
            : res.mode === "insert"
              ? `Pasted ${res.name} to Slot ${res.slot + 1}`
              : `Pasted ${res.name} into Slot ${res.slot + 1}`;
        showToast(msg, true);
      })
      .catch(() => {});
  } else if (mod && keyLow === "d") {
    if (selected.kind !== "slot" || !state) return;
    const blk = state.rig.slots[selected.slot];
    if (!blk || blk.plugin_uid === "builtin:split" || blk.plugin_uid === "builtin:mix") return;
    if (state.rig.slots.length >= 32) return;
    e.preventDefault();
    apiPost<{ ok: boolean; slot: number }>("/api/chain/slot/duplicate", { slot: selected.slot })
      .then((res) => {
        selected = { kind: "slot", slot: res.slot };
        showToast(`Duplicated ${blk.name} to Slot ${res.slot + 1}`, true);
      })
      .catch(() => {});
  } else if (!mod && (e.key === "t" || e.key === "T")) {
    tuner.toggle();
    render();
  } else if (!mod && e.key === "ArrowLeft") {
    runGuardedRigSwitch("/api/rigs/step", { delta: -1 }, "switching to the previous rig");
  } else if (!mod && e.key === "ArrowRight") {
    runGuardedRigSwitch("/api/rigs/step", { delta: 1 }, "switching to the next rig");
  }
});

// Warn before closing/reloading browser tab while rig has unsaved edits, and flush any debounced draft.
window.addEventListener("beforeunload", (e) => {
  if (state?.history.dirty) {
    try {
      navigator.sendBeacon?.("/api/rigs/flush-draft", "{}");
    } catch {
      // best effort
    }
    if (!allowUnloadWithoutPrompt) {
      e.preventDefault();
      e.returnValue = "";
    }
  }
});

// Desktop app window-close confirmation hook invoked by Tauri CloseRequested when rig is dirty.
(window as unknown as { __rigfoundryRequestClose?: () => void }).__rigfoundryRequestClose = () => {
  const s = state;
  if (!s || !s.history.dirty) {
    allowUnloadWithoutPrompt = true;
    apiPost("/api/app/confirm-close", {}).catch(() => {});
    return;
  }
  if (unsavedModalOpen) return;
  unsavedModalOpen = true;
  openUnsavedChangesModal({
    rigName: s.rig.name,
    draftSavedAt: s.history.draft_saved_at,
    actionVerb: "Quit",
    targetLabel: "closing RigFoundry",
    onSaveAndProceed: async () => {
      unsavedModalOpen = false;
      allowUnloadWithoutPrompt = true;
      try {
        await apiPost("/api/rigs/save", {});
      } catch {
        allowUnloadWithoutPrompt = false;
        return;
      }
      await apiPost("/api/app/confirm-close", {}).catch(() => {});
    },
    onKeepDraftAndProceed: async () => {
      unsavedModalOpen = false;
      allowUnloadWithoutPrompt = true;
      await apiPost("/api/rigs/flush-draft", {}).catch(() => {});
      await apiPost("/api/app/confirm-close", {}).catch(() => {});
    },
    onDiscardAndProceed: async () => {
      unsavedModalOpen = false;
      allowUnloadWithoutPrompt = true;
      await apiPost("/api/rigs/discard-draft", { revert: false }).catch(() => {});
      await apiPost("/api/app/confirm-close", {}).catch(() => {});
    },
    onCancel: () => {
      unsavedModalOpen = false;
    },
  });
};

connectWs({
  onStateChanged: () => {
    // Never tear down the DOM while the user is actively dragging a knob or slider!
    if (isAnyControlDragging()) {
      pendingRefresh = true;
      return;
    }
    // Skip redundant full re-render on immediate echo of our own continuous drag write
    if (performance.now() < suppressEchoUntil) {
      pendingRefresh = true;
      scheduleSyncWhenIdle(260);
      return;
    }
    refresh();
  },
  onParamSync: (slot, updates) => {
    if (!state?.rig.slots[slot]) return;
    for (const [idx, val] of updates) {
      state.rig.slots[slot]!.params[String(idx)] = val;
      if (selected.kind === "slot" && selected.slot === slot) {
        const el = document.querySelector<KnobElement>(
          `[data-param-slot="${slot}"][data-param-index="${idx}"]`,
        );
        el?.setExternalValue?.(val);
      }
    }
  },
  onTelemetry: (t) => {
    updateTelemetryDom(t);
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
    if (isTap) pulseTempoLeds();
  },
  onConnectionChange: (c) => {
    wsConnected = c;
    document.getElementById("lanBtn")?.classList.toggle("off", !c);
  },
});

refresh();
