export interface KnobSpec {
  label: string;
  /** Original plugin parameter name when `label` may be customized */
  originalLabel?: string;
  /** Normalized 0..1 */
  norm: number;
  defaultNorm: number;
  formatValue: (norm: number) => string;
  /** Optional clean text to prefill inline value editor */
  editValue?: (norm: number) => string;
  /** Parse typed value string into normalized 0..1 (null if invalid) */
  parseValue?: (raw: string) => number | null;
  mode: "knobs" | "sliders";
  onChange: (norm: number) => void;
  pinned?: boolean;
  onTogglePin?: () => void;
  onMidiLearn?: () => void;
  /** When provided, clicking the label (or ✎ tool) renames the knob; empty string resets to original */
  onRenameLabel?: (nextLabel: string) => void;
}

export function parseNumberToken(raw: string, allowK = false): number | null {
  const s = raw.trim().toLowerCase().replace(/,/g, "");
  if (!s) return null;
  const m = s.match(/^([+-]?(?:\d+\.?\d*|\.\d+))\s*(k(?:hz)?)?/i);
  if (!m) return null;
  let num = parseFloat(m[1]);
  if (!Number.isFinite(num)) return null;
  if (allowK && m[2]) num *= 1000;
  return num;
}

export function parseLinear(min: number, max: number, allowK = false): (raw: string) => number | null {
  return (raw: string) => {
    const num = parseNumberToken(raw, allowK);
    if (num === null || max === min) return null;
    return Math.max(0, Math.min(1, (num - min) / (max - min)));
  };
}

export function parsePercent(raw: string): number | null {
  const num = parseNumberToken(raw, false);
  if (num === null) return null;
  return Math.max(0, Math.min(1, num / 100));
}

export function parsePan(raw: string): number | null {
  const s = raw.trim().toUpperCase();
  if (!s) return null;
  if (s === "C" || s === "CENTER" || s === "0") return 0.5;
  const lMatch = s.match(/^L\s*(\d+(?:\.\d+)?)$/);
  if (lMatch) {
    const v = Math.max(0, Math.min(100, parseFloat(lMatch[1])));
    return Math.max(0, Math.min(1, 0.5 - v / 200));
  }
  const rMatch = s.match(/^R\s*(\d+(?:\.\d+)?)$/);
  if (rMatch) {
    const v = Math.max(0, Math.min(100, parseFloat(rMatch[1])));
    return Math.max(0, Math.min(1, 0.5 + v / 200));
  }
  const num = parseNumberToken(s, false);
  if (num === null) return null;
  return Math.max(0, Math.min(1, (num + 100) / 200));
}

export function parseToggle(raw: string): number | null {
  const s = raw.trim().toLowerCase();
  if (s === "on" || s === "1" || s === "true" || s === "yes") return 1;
  if (s === "off" || s === "0" || s === "false" || s === "no") return 0;
  return null;
}

function defaultEditString(formatted: string): string {
  const trimmed = formatted.trim();
  const m = trimmed.match(/^([+-]?(?:\d+\.?\d*|\.\d+))/);
  return m ? m[1] : trimmed;
}

const START_ANG = 135; // degrees (bottom-left)
const SWEEP_ANG = 270; // degrees clockwise

let activeDrags = 0;
const dragEndListeners = new Set<() => void>();

export function isAnyControlDragging(): boolean {
  return activeDrags > 0;
}

export function onAllDragsEnded(cb: () => void): () => void {
  dragEndListeners.add(cb);
  return () => dragEndListeners.delete(cb);
}

function beginDrag() {
  activeDrags += 1;
}

function endDragGlobal() {
  activeDrags = Math.max(0, activeDrags - 1);
  if (activeDrags === 0) {
    for (const cb of dragEndListeners) cb();
  }
}

function polar(cx: number, cy: number, r: number, deg: number): [number, number] {
  const rad = (deg * Math.PI) / 180;
  return [cx + r * Math.cos(rad), cy + r * Math.sin(rad)];
}

function arcPath(cx: number, cy: number, r: number, startDeg: number, endDeg: number): string {
  const [x1, y1] = polar(cx, cy, r, startDeg);
  const [x2, y2] = polar(cx, cy, r, endDeg);
  const large = endDeg - startDeg > 180 ? 1 : 0;
  return `M ${x1.toFixed(2)} ${y1.toFixed(2)} A ${r} ${r} 0 ${large} 1 ${x2.toFixed(2)} ${y2.toFixed(2)}`;
}

export interface KnobElement extends HTMLElement {
  setExternalValue?: (norm: number) => void;
}

export function createKnobControl(spec: KnobSpec): KnobElement {
  let current = Math.max(0, Math.min(1, spec.norm));

  const toolsHtml = () => {
    if (!spec.onTogglePin && !spec.onMidiLearn && !spec.onRenameLabel) return "";
    return `<div class="knob-tools">
      ${spec.onRenameLabel ? `<button type="button" class="mini-act" data-act="rename" title="Rename parameter knob">✎</button>` : ""}
      ${spec.onTogglePin ? `<button type="button" class="mini-act ${spec.pinned ? "pinned" : ""}" data-act="pin" title="${spec.pinned ? "Unpin" : "Pin to top"}">★</button>` : ""}
      ${spec.onMidiLearn ? `<button type="button" class="mini-act" data-act="midi" title="MIDI Learn parameter">M</button>` : ""}
    </div>`;
  };

  const isCustomized = !!(spec.originalLabel && spec.label !== spec.originalLabel);
  const labelTitle = spec.onRenameLabel
    ? isCustomized
      ? `${spec.label} (original: ${spec.originalLabel}) — Click to rename`
      : `${spec.label} — Click to rename`
    : spec.label;

  let editingVal = false;
  let editingLabel = false;

  const attachValueEditor = (valEl: HTMLElement, applyNorm: (n: number) => void) => {
    valEl.classList.add("editable");
    valEl.title = "Click to type a value";
    valEl.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (editingVal) return;
      editingVal = true;
      beginDrag();
      const inp = document.createElement("input");
      inp.type = "text";
      inp.className = "knob-inline-input";
      const formatted = spec.formatValue(current);
      inp.value = spec.editValue ? spec.editValue(current) : defaultEditString(formatted);
      valEl.textContent = "";
      valEl.appendChild(inp);
      inp.focus();
      inp.select();

      let finished = false;
      const finish = (commit: boolean) => {
        if (finished) return;
        finished = true;
        const raw = inp.value;
        editingVal = false;
        if (commit) {
          const parser = spec.parseValue ?? parsePercent;
          const parsed = parser(raw);
          if (parsed !== null && Number.isFinite(parsed)) {
            current = Math.max(0, Math.min(1, parsed));
            applyNorm(current);
            spec.onChange(current);
          } else {
            valEl.textContent = spec.formatValue(current);
          }
        } else {
          valEl.textContent = spec.formatValue(current);
        }
        endDragGlobal();
      };

      inp.addEventListener("keydown", (ke) => {
        if (ke.key === "Enter") {
          ke.preventDefault();
          finish(true);
        } else if (ke.key === "Escape") {
          ke.preventDefault();
          finish(false);
        }
      });
      inp.addEventListener("pointerdown", (pe) => pe.stopPropagation());
      inp.addEventListener("click", (ce) => ce.stopPropagation());
      inp.addEventListener("blur", () => finish(true));
    });
  };

  const attachLabelEditor = (labelEl: HTMLElement, cell: HTMLElement) => {
    if (!spec.onRenameLabel) return;
    labelEl.classList.add("editable");
    if (isCustomized) labelEl.classList.add("customized");
    const startRename = (ev?: Event) => {
      ev?.stopPropagation();
      if (editingLabel) return;
      editingLabel = true;
      beginDrag();
      const inp = document.createElement("input");
      inp.type = "text";
      inp.className = "knob-label-input";
      inp.maxLength = 48;
      inp.value = spec.label;
      inp.placeholder = spec.originalLabel || spec.label;
      inp.title = "Enter custom name (leave empty to reset to plugin default)";
      labelEl.textContent = "";
      labelEl.appendChild(inp);
      inp.focus();
      inp.select();

      let finished = false;
      const finish = (commit: boolean) => {
        if (finished) return;
        finished = true;
        const next = inp.value.trim();
        editingLabel = false;
        const orig = spec.originalLabel || spec.label;
        const effective = next || orig;
        labelEl.textContent = effective;
        if (commit) {
          const changed = next === "" ? spec.label !== orig : next !== spec.label;
          if (changed) {
            spec.onRenameLabel?.(next === orig ? "" : next);
          }
        }
        endDragGlobal();
      };

      inp.addEventListener("keydown", (ke) => {
        if (ke.key === "Enter") {
          ke.preventDefault();
          finish(true);
        } else if (ke.key === "Escape") {
          ke.preventDefault();
          finish(false);
        }
      });
      inp.addEventListener("pointerdown", (pe) => pe.stopPropagation());
      inp.addEventListener("click", (ce) => ce.stopPropagation());
      inp.addEventListener("blur", () => finish(true));
    };

    labelEl.addEventListener("click", startRename);
    cell.querySelector('[data-act="rename"]')?.addEventListener("click", startRename);
  };

  if (spec.mode === "sliders") {
    const cell: KnobElement = document.createElement("div");
    cell.className = "slider-cell";
    cell.innerHTML = `
      <span class="label-xs slider-label" data-label title="${escapeHtml(labelTitle)}">${escapeHtml(spec.label)}</span>
      <span class="knob-val" data-val>${escapeHtml(spec.formatValue(current))}</span>
      <input type="range" min="0" max="1" step="0.002" value="${current}" />
      ${toolsHtml()}
    `;
    const range = cell.querySelector("input") as HTMLInputElement;
    const valEl = cell.querySelector("[data-val]") as HTMLElement;
    const labelEl = cell.querySelector("[data-label]") as HTMLElement;
    let draggingSlider = false;
    const applySlider = (n: number) => {
      range.value = String(n);
      valEl.textContent = spec.formatValue(n);
    };
    cell.setExternalValue = (norm: number) => {
      if (draggingSlider || editingVal) return;
      current = Math.max(0, Math.min(1, norm));
      applySlider(current);
    };
    const finishSlider = () => {
      if (!draggingSlider) return;
      draggingSlider = false;
      window.removeEventListener("pointerup", finishSlider);
      window.removeEventListener("pointercancel", finishSlider);
      endDragGlobal();
    };
    range.addEventListener("pointerdown", () => {
      if (!draggingSlider) {
        draggingSlider = true;
        beginDrag();
        window.addEventListener("pointerup", finishSlider);
        window.addEventListener("pointercancel", finishSlider);
      }
    });
    range.addEventListener("input", () => {
      current = parseFloat(range.value);
      valEl.textContent = spec.formatValue(current);
      spec.onChange(current);
    });
    range.addEventListener("dblclick", () => {
      current = spec.defaultNorm;
      applySlider(current);
      spec.onChange(current);
    });
    attachValueEditor(valEl, applySlider);
    attachLabelEditor(labelEl, cell);
    wireMiniTools(cell, spec);
    return cell;
  }

  const cell: KnobElement = document.createElement("div");
  cell.className = "knob-cell";

  const trackD = arcPath(32, 32, 24, START_ANG, START_ANG + SWEEP_ANG);
  cell.innerHTML = `
    ${toolsHtml()}
    <svg class="knob-svg" viewBox="0 0 64 64" role="slider" aria-label="${escapeHtml(spec.label)}" aria-valuemin="0" aria-valuemax="1" aria-valuenow="${current.toFixed(3)}">
      <path class="knob-track" d="${trackD}" />
      <path class="knob-arc" data-arc d="" />
      <circle class="knob-cap" cx="32" cy="32" r="17" />
      <line class="knob-ptr" data-ptr x1="32" y1="32" x2="32" y2="18" />
    </svg>
    <div class="knob-val" data-val>${escapeHtml(spec.formatValue(current))}</div>
    <div class="knob-name" data-label title="${escapeHtml(labelTitle)}">${escapeHtml(spec.label)}</div>
  `;

  const svg = cell.querySelector("svg") as SVGSVGElement;
  const arcEl = cell.querySelector("[data-arc]") as SVGPathElement;
  const ptrEl = cell.querySelector("[data-ptr]") as SVGLineElement;
  const valEl = cell.querySelector("[data-val]") as HTMLElement;
  const labelEl = cell.querySelector("[data-label]") as HTMLElement;

  const updateVisual = (v: number) => {
    const clamped = Math.max(0, Math.min(1, v));
    const endDeg = START_ANG + Math.max(0.005, clamped) * SWEEP_ANG;
    arcEl.setAttribute("d", clamped > 0.002 ? arcPath(32, 32, 24, START_ANG, endDeg) : "");
    const [px, py] = polar(32, 32, 13.5, START_ANG + clamped * SWEEP_ANG);
    const [ix, iy] = polar(32, 32, 5, START_ANG + clamped * SWEEP_ANG);
    ptrEl.setAttribute("x1", ix.toFixed(2));
    ptrEl.setAttribute("y1", iy.toFixed(2));
    ptrEl.setAttribute("x2", px.toFixed(2));
    ptrEl.setAttribute("y2", py.toFixed(2));
    if (!editingVal) {
      valEl.textContent = spec.formatValue(clamped);
    }
    svg.setAttribute("aria-valuenow", clamped.toFixed(3));
  };
  updateVisual(current);
  let draggingKnob = false;
  cell.setExternalValue = (norm: number) => {
    if (draggingKnob || editingVal) return;
    current = Math.max(0, Math.min(1, norm));
    updateVisual(current);
  };
  attachValueEditor(valEl, updateVisual);
  attachLabelEditor(labelEl, cell);

  svg.addEventListener("pointerdown", (downEv) => {
    if (downEv.button !== 0) return;
    downEv.preventDefault();
    downEv.stopPropagation();

    let lastX = downEv.clientX;
    let lastY = downEv.clientY;
    draggingKnob = true;
    beginDrag();
    document.body.style.cursor = "ns-resize";

    const onMove = (moveEv: PointerEvent) => {
      moveEv.preventDefault();
      // Support both vertical (up/down) and horizontal (right/left) dragging seamlessly,
      // and accumulate incremental deltas so moving back and forth responds immediately even after hitting 0 or 1.
      const dx = moveEv.clientX - lastX;
      const dy = lastY - moveEv.clientY;
      lastX = moveEv.clientX;
      lastY = moveEv.clientY;

      const scale = moveEv.shiftKey ? 520 : 150;
      const delta = (Math.abs(dy) >= Math.abs(dx) ? dy : dx) / scale;
      const next = Math.max(0, Math.min(1, current + delta));
      if (Math.abs(next - current) > 0.0005) {
        current = next;
        updateVisual(current);
        spec.onChange(current);
      }
    };

    const cleanup = () => {
      draggingKnob = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", cleanup);
      window.removeEventListener("pointercancel", cleanup);
      document.body.style.cursor = "";
      endDragGlobal();
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", cleanup);
    window.addEventListener("pointercancel", cleanup);
  });

  svg.addEventListener("wheel", (e) => {
    e.preventDefault();
    const step = e.shiftKey ? 0.005 : 0.025;
    current = Math.max(0, Math.min(1, current + (e.deltaY < 0 ? step : -step)));
    updateVisual(current);
    spec.onChange(current);
  }, { passive: false });

  svg.addEventListener("dblclick", (e) => {
    e.preventDefault();
    current = spec.defaultNorm;
    updateVisual(current);
    spec.onChange(current);
  });

  wireMiniTools(cell, spec);
  return cell;
}

function wireMiniTools(cell: HTMLElement, spec: KnobSpec) {
  const pinBtn = cell.querySelector('[data-act="pin"]');
  pinBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    spec.onTogglePin?.();
  });
  const midiBtn = cell.querySelector('[data-act="midi"]');
  midiBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    spec.onMidiLearn?.();
  });
}

export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]!));
}
