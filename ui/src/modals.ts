import {
  apiPost,
  consolidateCaptureLibrary,
  deleteCaptureFile,
  deleteDiFile,
  getAudioDevices,
  getDiFiles,
  getIrFiles,
  getPlugins,
  getState,
  importCaptureFolder,
  pickFolder,
  restartAudioEngine,
  restartRigFoundry,
  renameDiFile,
  rescanPlugins,
  showToast,
  toggleCaptureFavorite,
  uploadCaptureFile,
  uploadTestWav,
  type CaptureFileEntry,
  type CaptureKind,
  type CaptureLibraryRoot,
  type DiFileEntry,
} from "./api/client";
import { blockAccentColor, blockGlyphSvg, CATEGORY_COLOR, CATEGORY_LABEL, categoryGlyphSvg } from "./icons";
import {
  bandwidthFreqs,
  biquadMagDb,
  computeBiquadCoeffs,
  fmtEqDb,
  fmtEqFreq,
  freqToNoteName,
  qFromBandwidthHandle,
  snapEqFreq,
} from "./eq_graph";
import { escapeHtml, parseNumberToken } from "./knobs";
import {
  slotDisplayName,
  type AppConfig,
  type BlockPresetSummary,
  type ExpressionPedalAssignment,
  type FootswitchAssignment,
  type FullStateDto,
  type GlobalEqConfig,
  type ParamOverride,
  type GlobalEqPreset,
  type ParameterDescriptor,
  type PluginCategory,
  type PluginDescriptor,
  type PluginFormat,
  type SceneSlotState,
  type SlotBlock,
  type SlotStrip,
  type UiMode,
  type UiProfilesConfig,
  type UiVisibilityConfig,
} from "./types";

function beginModalRender(body: HTMLElement): () => void {
  const prevWinX = window.scrollX;
  const prevWinY = window.scrollY;
  const prevBodyTop = body.scrollTop;
  const prevBodyLeft = body.scrollLeft;
  const innerSelectors = [
    ".cap-tree-scroll",
    ".cap-list-scroll",
    ".sl-list",
    ".knob-map-list",
    ".picker-list",
  ];
  const innerScrolls: [string, number, number][] = [];
  for (const sel of innerSelectors) {
    body.querySelectorAll<HTMLElement>(sel).forEach((el, idx) => {
      if (el.scrollTop > 0) {
        innerScrolls.push([sel, idx, el.scrollTop]);
      }
    });
  }
  const prevMinH = body.style.minHeight;
  if (body.clientHeight > 0) {
    body.style.minHeight = `${body.clientHeight}px`;
  }
  return () => {
    body.style.minHeight = prevMinH;
    body.scrollTop = prevBodyTop;
    body.scrollLeft = prevBodyLeft;
    for (const [sel, idx, top] of innerScrolls) {
      const el = body.querySelectorAll<HTMLElement>(sel)[idx];
      if (el) el.scrollTop = top;
    }
    if (window.scrollX !== prevWinX || window.scrollY !== prevWinY) {
      window.scrollTo(prevWinX, prevWinY);
    }
  };
}

function openModalShell(
  title: string,
  bodyBuilder: (body: HTMLElement, close: () => void) => void,
  wide = true,
  sizeStorageKey?: string,
  onClose?: () => void,
) {
  const backdrop = document.createElement("div");
  backdrop.className = "modal-backdrop";
  backdrop.innerHTML = `
    <div class="modal-box ${wide ? "resizable" : ""}" style="${wide ? "" : "width:min(540px,95vw)"}">
      <div class="modal-head">
        <h3>${escapeHtml(title)}</h3>
        <button type="button" class="btn" data-close>✕</button>
      </div>
      <div class="modal-body"></div>
      ${wide ? `<div class="modal-resize-grip" data-resize-grip title="Drag to resize dialog (double-click to reset)"></div>` : ""}
    </div>
  `;
  const box = backdrop.querySelector(".modal-box") as HTMLElement;

  if (wide && sizeStorageKey) {
    try {
      const saved = JSON.parse(localStorage.getItem(sizeStorageKey) || "null");
      if (saved && typeof saved.w === "number" && typeof saved.h === "number") {
        const w = Math.max(360, Math.min(saved.w, window.innerWidth * 0.96));
        const h = Math.max(320, Math.min(saved.h, window.innerHeight * 0.92));
        box.style.width = `${Math.round(w)}px`;
        box.style.height = `${Math.round(h)}px`;
      }
    } catch {
      // ignore invalid stored size
    }
  }

  const grip = backdrop.querySelector<HTMLElement>("[data-resize-grip]");
  if (grip) {
    grip.addEventListener("dblclick", () => {
      box.style.width = "";
      box.style.height = "";
      if (sizeStorageKey) {
        try { localStorage.removeItem(sizeStorageKey); } catch {}
      }
    });
    grip.addEventListener("pointerdown", (downEv) => {
      if (downEv.button !== 0) return;
      downEv.preventDefault();
      downEv.stopPropagation();
      const startX = downEv.clientX;
      const startY = downEv.clientY;
      const rect = box.getBoundingClientRect();
      const startW = rect.width;
      const startH = rect.height;

      const onMove = (ev: PointerEvent) => {
        // Because the modal is centered inside .modal-backdrop, 2x delta keeps the dragged
        // bottom-right corner locked smoothly under the pointer.
        const maxW = window.innerWidth * 0.96;
        const maxH = window.innerHeight * 0.92;
        const minW = Math.min(360, window.innerWidth * 0.94);
        const minH = 320;
        const nextW = Math.max(minW, Math.min(maxW, startW + (ev.clientX - startX) * 2));
        const nextH = Math.max(minH, Math.min(maxH, startH + (ev.clientY - startY) * 2));
        box.style.width = `${Math.round(nextW)}px`;
        box.style.height = `${Math.round(nextH)}px`;
      };

      const onUp = () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onUp);
        if (sizeStorageKey) {
          const r = box.getBoundingClientRect();
          try {
            localStorage.setItem(sizeStorageKey, JSON.stringify({ w: Math.round(r.width), h: Math.round(r.height) }));
          } catch {}
        }
      };

      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onUp);
    });
  }

  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    backdrop.remove();
    onClose?.();
  };
  backdrop.addEventListener("click", (e) => {
    if (e.target === backdrop) close();
  });
  backdrop.querySelector("[data-close]")?.addEventListener("click", close);
  const body = backdrop.querySelector(".modal-body") as HTMLElement;
  bodyBuilder(body, close);
  document.body.appendChild(backdrop);
  return close;
}

export function openPromptModal(
  title: string,
  opts: { label?: string; defaultValue?: string; placeholder?: string; confirmText?: string },
  onSubmit: (value: string) => void | Promise<void>,
) {
  openModalShell(
    title,
    (body, close) => {
      body.innerHTML = `
        <form id="promptForm" style="display:flex;flex-direction:column;gap:12px">
          ${opts.label ? `<span class="label-xs">${escapeHtml(opts.label)}</span>` : ""}
          <input type="text" class="input-field" id="promptInput" value="${escapeHtml(opts.defaultValue || "")}" placeholder="${escapeHtml(opts.placeholder || "")}" autocomplete="off" />
          <div style="display:flex;justify-content:flex-end;gap:8px;margin-top:4px">
            <button type="button" class="btn" data-cancel>Cancel</button>
            <button type="submit" class="btn primary">${escapeHtml(opts.confirmText || "OK")}</button>
          </div>
        </form>
      `;
      const input = body.querySelector("#promptInput") as HTMLInputElement;
      const form = body.querySelector("#promptForm") as HTMLFormElement;
      body.querySelector("[data-cancel]")?.addEventListener("click", close);
      input.addEventListener("keydown", (e) => {
        if (e.key === "Escape") close();
      });
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const val = input.value.trim();
        if (!val) {
          input.focus();
          return;
        }
        close();
        await onSubmit(val);
      });
      window.setTimeout(() => {
        input.focus();
        input.select();
      }, 20);
    },
    false,
  );
}

const RIG_COLOR_SWATCHES: [string, string][] = [
  ["#3ddc97", "Mint"],
  ["#3b82f6", "Blue"],
  ["#f59e0b", "Amber"],
  ["#ef4444", "Red"],
  ["#ec4899", "Pink"],
  ["#a855f7", "Purple"],
  ["#06b6d4", "Cyan"],
  ["#84cc16", "Lime"],
];

export function openRenameRigModal(
  currentName: string,
  currentColor: string,
  onSubmit: (name: string, color: string, clearSpillover: boolean) => void | Promise<void>,
  currentClearSpillover = false,
) {
  let chosenColor = currentColor || "#3ddc97";
  openModalShell(
    "Rig Settings",
    (body, close) => {
      body.innerHTML = `
        <form id="renameRigForm" style="display:flex;flex-direction:column;gap:14px">
          <div style="display:flex;flex-direction:column;gap:6px">
            <span class="label-xs">Rig Name</span>
            <input type="text" class="input-field" id="renameRigInput" value="${escapeHtml(currentName)}" autocomplete="off"
              style="border-color:color-mix(in srgb, ${escapeHtml(chosenColor)} 65%, var(--line))" />
          </div>
          <div style="display:flex;flex-direction:column;gap:8px">
            <span class="label-xs">Rig Color</span>
            <div class="rig-color-swatches" id="renameColorRow">
              ${RIG_COLOR_SWATCHES.map(
                ([hex, lbl]) => `
                  <button type="button" class="rig-color-swatch ${chosenColor.toLowerCase() === hex ? "selected" : ""}"
                    data-swatch="${hex}" title="${lbl}" style="--sw:${hex}">
                    <span class="color-dot" style="width:16px;height:16px;background:${hex};color:${hex}"></span>
                  </button>`,
              ).join("")}
            </div>
          </div>
          <label style="display:flex;align-items:flex-start;gap:8px;padding:9px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px;cursor:pointer;font-size:12px;line-height:1.35">
            <input type="checkbox" id="renameClearSpillover" ${currentClearSpillover ? "checked" : ""} style="margin-top:2px" />
            <span>
              <strong>Silence previous rig spillover</strong><br />
              <span style="color:var(--muted)">Flush lingering reverb &amp; delay tails when switching into this rig</span>
            </span>
          </label>
          <div style="display:flex;justify-content:flex-end;gap:8px;margin-top:4px">
            <button type="button" class="btn" data-cancel>Cancel</button>
            <button type="submit" class="btn primary">Save</button>
          </div>
        </form>
      `;

      const input = body.querySelector("#renameRigInput") as HTMLInputElement;
      const spillCb = body.querySelector("#renameClearSpillover") as HTMLInputElement;
      const form = body.querySelector("#renameRigForm") as HTMLFormElement;
      const swatches = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-swatch]"));

      swatches.forEach((btn) => {
        btn.addEventListener("click", () => {
          chosenColor = btn.dataset.swatch!;
          swatches.forEach((s) => s.classList.toggle("selected", s === btn));
          input.style.borderColor = `color-mix(in srgb, ${chosenColor} 65%, var(--line))`;
        });
      });

      body.querySelector("[data-cancel]")?.addEventListener("click", close);
      input.addEventListener("keydown", (e) => {
        if (e.key === "Escape") close();
      });
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const val = input.value.trim();
        if (!val) return;
        const clearSpill = !!spillCb.checked;
        close();
        await onSubmit(val, chosenColor, clearSpill);
      });

      requestAnimationFrame(() => {
        input.focus();
        input.select();
      });
    },
    false,
  );
}

const SLOT_ICON_CATEGORIES: PluginCategory[] = [
  "distortion",
  "amp",
  "cab",
  "dynamics",
  "eq",
  "modulation",
  "delay",
  "reverb",
  "pitch",
  "utility",
  "other",
];

const SLOT_COLOR_SWATCHES: [string, string][] = [
  ["#f59e0b", "Amber"],
  ["#ef4444", "Red"],
  ["#f97316", "Orange"],
  ["#eab308", "Gold"],
  ["#3ddc97", "Mint"],
  ["#3b82f6", "Blue"],
  ["#ec4899", "Pink"],
  ["#a855f7", "Purple"],
  ["#06b6d4", "Cyan"],
  ["#94a3b8", "Slate"],
];

export function openRenameSlotModal(
  slotIndex: number,
  block: SlotBlock,
  onSubmit: (
    customName: string | null,
    customCategory: PluginCategory | null,
    customColor: string | null,
  ) => void | Promise<void>,
) {
  const pluginName = block.name;
  let chosenCat: PluginCategory = block.custom_category || block.category;
  let chosenColor: string | null = block.custom_color?.trim() || null;
  const hasCustom =
    !!block.custom_name?.trim() ||
    (!!block.custom_category && block.custom_category !== block.category) ||
    !!chosenColor;

  openModalShell(
    `Customize Block · Slot ${slotIndex + 1}`,
    (body, close) => {
      const activeColor = () => chosenColor || CATEGORY_COLOR[chosenCat] || "#3ddc97";

      const renderPreview = () => {
        const pv = body.querySelector<HTMLElement>("#slotCustPreview");
        if (!pv) return;
        const c = activeColor();
        pv.style.setProperty("--cat", c);
        pv.innerHTML = categoryGlyphSvg(chosenCat);
        const inp = body.querySelector<HTMLInputElement>("#renameSlotInput");
        if (inp) inp.style.borderColor = `color-mix(in srgb, ${c} 65%, var(--line))`;
      };

      body.innerHTML = `
        <form id="renameSlotForm" style="display:flex;flex-direction:column;gap:14px">
          <div style="display:flex;align-items:center;gap:12px">
            <div class="ed-icon" id="slotCustPreview" style="--cat:${escapeHtml(activeColor())};flex:none">${categoryGlyphSvg(chosenCat)}</div>
            <div style="flex:1;min-width:0;display:flex;flex-direction:column;gap:5px">
              <span class="label-xs">Custom Label</span>
              <input type="text" class="input-field" id="renameSlotInput" maxlength="48"
                placeholder="${escapeHtml(pluginName)}"
                value="${escapeHtml(block.custom_name?.trim() || pluginName)}" autocomplete="off"
                style="border-color:color-mix(in srgb, ${escapeHtml(activeColor())} 65%, var(--line))" />
            </div>
          </div>

          <div style="display:flex;flex-direction:column;gap:7px">
            <span class="label-xs">Block Icon &amp; Role</span>
            <div class="slot-icon-grid" id="slotIconGrid">
              ${SLOT_ICON_CATEGORIES.map((cat) => {
                const c = CATEGORY_COLOR[cat];
                return `<button type="button" class="slot-icon-opt ${chosenCat === cat ? "selected" : ""}" data-cat="${cat}" style="--sw:${c}" title="${CATEGORY_LABEL[cat]}">
                  <span class="slot-icon-glyph">${categoryGlyphSvg(cat)}</span>
                  <span class="slot-icon-lbl">${escapeHtml(CATEGORY_LABEL[cat])}</span>
                </button>`;
              }).join("")}
            </div>
          </div>

          <div style="display:flex;flex-direction:column;gap:7px">
            <span class="label-xs">Accent Color</span>
            <div class="rig-color-swatches" id="slotColorRow">
              <button type="button" class="btn slot-color-auto ${chosenColor === null ? "primary" : ""}" data-slot-color="" style="padding:5px 10px;font-size:11px" title="Match the selected icon's default color">Auto</button>
              ${SLOT_COLOR_SWATCHES.map(
                ([hex, lbl]) => `
                  <button type="button" class="rig-color-swatch ${chosenColor?.toLowerCase() === hex ? "selected" : ""}"
                    data-slot-color="${hex}" title="${lbl}" style="--sw:${hex}">
                    <span class="color-dot" style="width:15px;height:15px;background:${hex};color:${hex}"></span>
                  </button>`,
              ).join("")}
            </div>
          </div>

          <div style="font-size:12px;color:var(--muted)">
            Underlying plugin: <strong>${escapeHtml(pluginName)}</strong> (${CATEGORY_LABEL[block.category]}) · Leave label blank or click Reset to restore defaults.
          </div>

          <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;margin-top:2px;flex-wrap:wrap">
            ${
              hasCustom
                ? `<button type="button" class="btn" id="renameSlotReset">↺ Reset to Default</button>`
                : `<span></span>`
            }
            <div style="display:flex;gap:8px">
              <button type="button" class="btn" data-cancel>Cancel</button>
              <button type="submit" class="btn primary">Save</button>
            </div>
          </div>
        </form>
      `;

      const input = body.querySelector("#renameSlotInput") as HTMLInputElement;
      const form = body.querySelector("#renameSlotForm") as HTMLFormElement;
      const catBtns = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-cat]"));
      const colorBtns = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-slot-color]"));

      catBtns.forEach((btn) => {
        btn.addEventListener("click", () => {
          chosenCat = btn.dataset.cat as PluginCategory;
          catBtns.forEach((b) => b.classList.toggle("selected", b === btn));
          renderPreview();
        });
      });

      colorBtns.forEach((btn) => {
        btn.addEventListener("click", () => {
          const v = btn.dataset.slotColor || "";
          chosenColor = v || null;
          colorBtns.forEach((b) => {
            const bv = b.dataset.slotColor || "";
            if (!bv) {
              b.classList.toggle("primary", chosenColor === null);
            } else {
              b.classList.toggle("selected", chosenColor?.toLowerCase() === bv.toLowerCase());
            }
          });
          renderPreview();
        });
      });

      body.querySelector("[data-cancel]")?.addEventListener("click", close);
      body.querySelector("#renameSlotReset")?.addEventListener("click", async () => {
        close();
        await onSubmit(null, null, null);
      });
      input.addEventListener("keydown", (e) => {
        if (e.key === "Escape") close();
      });
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const val = input.value.trim();
        const nextName = val && val !== pluginName ? val : null;
        const nextCat = chosenCat !== block.category ? chosenCat : null;
        close();
        await onSubmit(nextName, nextCat, chosenColor);
      });

      requestAnimationFrame(() => {
        input.focus();
        input.select();
      });
    },
    false,
  );
}

export function openConfirmModal(
  title: string,
  message: string,
  opts: { confirmText?: string; danger?: boolean },
  onConfirm: () => void | Promise<void>,
) {
  openModalShell(
    title,
    (body, close) => {
      body.innerHTML = `
        <div style="font-size:14px;line-height:1.45;color:var(--text)">${escapeHtml(message)}</div>
        <div style="display:flex;justify-content:flex-end;gap:8px;margin-top:8px">
          <button type="button" class="btn" data-cancel>Cancel</button>
          <button type="button" class="btn ${opts.danger ? "danger" : "primary"}" id="confirmOk">${escapeHtml(opts.confirmText || "Confirm")}</button>
        </div>
      `;
      body.querySelector("[data-cancel]")?.addEventListener("click", close);
      body.querySelector("#confirmOk")?.addEventListener("click", async () => {
        close();
        await onConfirm();
      });
    },
    false,
  );
}

export interface UnsavedChangesModalOptions {
  rigName: string;
  draftSavedAt?: string | null;
  actionVerb: string;
  targetLabel: string;
  onSaveAndProceed: () => void | Promise<void>;
  onKeepDraftAndProceed: () => void | Promise<void>;
  onDiscardAndProceed: () => void | Promise<void>;
  onCancel?: () => void;
}

export function openUnsavedChangesModal(opts: UnsavedChangesModalOptions) {
  let settled = false;
  const finish = () => {
    settled = true;
  };
  let draftLine = "An autosaved draft is protecting your edits.";
  if (opts.draftSavedAt) {
    const dt = new Date(opts.draftSavedAt);
    if (!Number.isNaN(dt.getTime())) {
      draftLine = `An autosaved recovery draft was saved at ${dt.toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" })}.`;
    }
  }
  const verb = escapeHtml(opts.actionVerb);
  openModalShell(
    "Unsaved Rig Changes",
    (body, close) => {
      body.innerHTML = `
        <div style="display:flex;flex-direction:column;gap:14px">
          <p style="margin:0;color:var(--text);font-size:14px;line-height:1.5">
            <strong>${escapeHtml(opts.rigName)}</strong> has unsaved edits before ${escapeHtml(opts.targetLabel)}.
          </p>
          <p style="margin:0;color:var(--muted);font-size:12px;line-height:1.45;padding:8px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px">
            ${escapeHtml(draftLine)} Choose whether to save permanently, keep the autosaved draft for later, or discard your edits.
          </p>
          <div style="display:flex;justify-content:flex-end;gap:8px;flex-wrap:wrap;margin-top:4px">
            <button type="button" class="btn" data-cancel>Cancel</button>
            <button type="button" class="btn danger" data-discard>Discard &amp; ${verb}</button>
            <button type="button" class="btn" data-keep>Keep Draft &amp; ${verb}</button>
            <button type="button" class="btn primary" data-save>Save &amp; ${verb}</button>
          </div>
        </div>
      `;
      body.querySelector("[data-cancel]")?.addEventListener("click", () => {
        finish();
        close();
        opts.onCancel?.();
      });
      body.querySelector("[data-discard]")?.addEventListener("click", async () => {
        finish();
        close();
        await opts.onDiscardAndProceed();
      });
      body.querySelector("[data-keep]")?.addEventListener("click", async () => {
        finish();
        close();
        await opts.onKeepDraftAndProceed();
      });
      body.querySelector("[data-save]")?.addEventListener("click", async () => {
        finish();
        close();
        await opts.onSaveAndProceed();
      });
      requestAnimationFrame(() => {
        (body.querySelector("[data-save]") as HTMLButtonElement | null)?.focus();
      });
    },
    false,
    undefined,
    () => {
      if (!settled) {
        opts.onCancel?.();
      }
    },
  );
}

// ---- 1. Plugin & Built-in Block Picker ----
export async function openPluginPicker(
  slot: number,
  onLoaded: () => void,
  lane = 0,
  recentUids: string[] = [],
  opts?: { onDeleteSlot?: () => void },
) {
  let catalog: PluginDescriptor[] = [];
  try {
    catalog = await getPlugins();
  } catch {
    catalog = [];
  }

  let fmtFilter: "all" | "favorites" | "recent" | PluginFormat = "all";
  let catFilter: "all" | PluginCategory = "all";
  let query = "";
  const recentRank = new Map<string, number>();
  recentUids.forEach((uid, idx) => recentRank.set(uid, idx));

  const laneLabel = lane === 1 ? " · Path B" : "";
  openModalShell(`Choose Plugin or DSP Block — Slot ${slot + 1}${laneLabel}`, (body, close) => {
    body.innerHTML = `
      <div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center">
        <div class="seg" data-fmt>
          <button type="button" data-v="all" class="active">All</button>
          <button type="button" data-v="favorites">★ Favorites</button>
          <button type="button" data-v="recent">Recent</button>
          <button type="button" data-v="au">AU</button>
          <button type="button" data-v="vst3">VST3</button>
          <button type="button" data-v="lv2">LV2</button>
          <button type="button" data-v="builtin">Built-in</button>
        </div>
        <input type="search" class="input-field" data-q placeholder="Search plugins, amps, delays, manufacturers…" style="flex:1;min-width:min(180px,100%)" />
        <button type="button" class="btn" data-rescan>↻ Rescan Plugins</button>
        ${opts?.onDeleteSlot ? `<button type="button" class="btn danger" data-del-slot title="Remove this empty slot from the chain">Remove Slot</button>` : ""}
      </div>
      <div style="display:flex;gap:5px;flex-wrap:wrap" data-cats></div>
      <div class="label-xs" data-count></div>
      <div class="plugin-list" data-list></div>
    `;

    const catsEl = body.querySelector("[data-cats]") as HTMLElement;
    const listEl = body.querySelector("[data-list]") as HTMLElement;
    const countEl = body.querySelector("[data-count]") as HTMLElement;
    const qInput = body.querySelector("[data-q]") as HTMLInputElement;
    const rescanBtn = body.querySelector("[data-rescan]") as HTMLButtonElement;
    body.querySelector("[data-del-slot]")?.addEventListener("click", () => {
      close();
      opts?.onDeleteSlot?.();
    });

    const allCats: ("all" | PluginCategory)[] = [
      "all", "amp", "cab", "distortion", "dynamics", "eq", "modulation", "delay", "reverb", "pitch", "utility", "other",
    ];

    const renderCats = () => {
      catsEl.innerHTML = allCats
        .map((c) => `<button type="button" class="btn ${catFilter === c ? "primary" : ""}" style="padding:4px 9px;font-size:11px" data-cat="${c}">${c === "all" ? "All Categories" : CATEGORY_LABEL[c]}</button>`)
        .join("");
      catsEl.querySelectorAll("button").forEach((b) => {
        b.addEventListener("click", () => {
          catFilter = b.dataset.cat as "all" | PluginCategory;
          renderCats();
          renderList();
        });
      });
    };

    const renderList = () => {
      const q = query.trim().toLowerCase();
      const filtered = catalog.filter((p) => {
        if (fmtFilter === "favorites" && !p.favorite) return false;
        if (fmtFilter === "recent" && !recentRank.has(p.uid)) return false;
        if (fmtFilter !== "all" && fmtFilter !== "favorites" && fmtFilter !== "recent" && p.format !== fmtFilter) return false;
        if (catFilter !== "all" && p.category !== catFilter) return false;
        if (q && !`${p.name} ${p.manufacturer} ${p.category} ${p.format}`.toLowerCase().includes(q)) return false;
        return true;
      });

      // Smart sort: Favorites first, then Recently Used (newest first), then alphabetical
      filtered.sort((a, b) => {
        if (fmtFilter === "recent") {
          return (recentRank.get(a.uid) ?? 999) - (recentRank.get(b.uid) ?? 999);
        }
        if (a.favorite !== b.favorite) return a.favorite ? -1 : 1;
        const ra = recentRank.has(a.uid) ? recentRank.get(a.uid)! : 999;
        const rb = recentRank.has(b.uid) ? recentRank.get(b.uid)! : 999;
        if (ra !== rb) return ra - rb;
        return a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
      });

      const auN = catalog.filter((p) => p.format === "au").length;
      const vstN = catalog.filter((p) => p.format === "vst3").length;
      const lv2N = catalog.filter((p) => p.format === "lv2").length;
      const builtinN = catalog.length - auN - vstN - lv2N;
      const favN = catalog.filter((p) => p.favorite).length;
      countEl.textContent = `Showing ${filtered.length} of ${catalog.length} blocks (${favN} ★ · ${auN} AU · ${vstN} VST3 · ${lv2N} LV2 · ${builtinN} Built-in)`;

      if (filtered.length === 0) {
        const emptyHint =
          fmtFilter === "favorites"
            ? `<div style="font-size:12px">Click the ☆ star on any plugin card to pin your go-to amps, pedals, and reverbs here.</div>`
            : fmtFilter === "recent"
              ? `<div style="font-size:12px">Plugins you load into slots will automatically appear here.</div>`
              : auN + vstN + lv2N === 0
                ? `<div style="font-size:12px">Click <strong>Rescan Plugins</strong> to discover installed AU, VST3, and LV2 plugins.</div>`
                : "";
        listEl.innerHTML = `<div class="empty-cta" style="grid-column:1/-1">
          <div>No plugins match your filter.</div>
          ${emptyHint}
        </div>`;
        return;
      }

      listEl.innerHTML = filtered
        .map((p) => {
          const isRecent = recentRank.has(p.uid);
          return `
          <div class="plugin-card" role="button" tabindex="0" data-uid="${escapeHtml(p.uid)}" title="${escapeHtml(`${p.name} (${p.manufacturer} · ${p.format.toUpperCase()})`)}" style="--cat:${blockAccentColor(p.uid, p.category)}">
            <span class="p-icon">${blockGlyphSvg(p.uid, p.category)}</span>
            <span class="p-meta">
              <div class="p-name">${escapeHtml(p.name)}</div>
              <div class="p-sub">${escapeHtml(p.manufacturer)} · ${CATEGORY_LABEL[p.category]}</div>
            </span>
            <span class="p-actions">
              ${isRecent && !p.favorite ? `<span class="pill recent" title="Recently used">Recent</span>` : ""}
              <span class="pill ${p.format}">${p.format === "builtin" ? "DSP" : p.format.toUpperCase()}</span>
              <button type="button" class="fav-star ${p.favorite ? "on" : ""}" data-fav-uid="${escapeHtml(p.uid)}" title="${p.favorite ? "Remove from Favorites" : "Add to Favorites"}" aria-label="Toggle favorite">${p.favorite ? "★" : "☆"}</button>
            </span>
          </div>
        `;
        })
        .join("");

      listEl.querySelectorAll<HTMLButtonElement>("[data-fav-uid]").forEach((star) => {
        star.addEventListener("click", async (ev) => {
          ev.stopPropagation();
          const uid = star.dataset.favUid!;
          const item = catalog.find((x) => x.uid === uid);
          if (!item) return;
          try {
            const res = await apiPost<{ ok: boolean; favorite: boolean }>("/api/plugins/favorite", { uid });
            item.favorite = res.favorite;
            renderList();
          } catch {
            // toast shown by apiPost
          }
        });
      });

      listEl.querySelectorAll<HTMLElement>(".plugin-card").forEach((card) => {
        const activate = async () => {
          const uid = card.dataset.uid!;
          if (card.dataset.loading === "1") return;
          card.dataset.loading = "1";
          card.style.opacity = "0.6";
          try {
            await apiPost("/api/chain/slot/load", { slot, uid, lane });
            close();
            onLoaded();
          } catch {
            card.dataset.loading = "0";
            card.style.opacity = "1";
          }
        };
        card.addEventListener("click", activate);
        card.addEventListener("keydown", (ev) => {
          if (ev.key === "Enter" || ev.key === " ") {
            ev.preventDefault();
            activate();
          }
        });
      });
    };

    body.querySelectorAll<HTMLButtonElement>("[data-fmt] button").forEach((b) => {
      b.addEventListener("click", () => {
        fmtFilter = b.dataset.v as typeof fmtFilter;
        body.querySelectorAll("[data-fmt] button").forEach((x) => x.classList.toggle("active", x === b));
        renderList();
      });
    });

    qInput.addEventListener("input", () => {
      query = qInput.value;
      renderList();
    });

    rescanBtn.addEventListener("click", async () => {
      rescanBtn.disabled = true;
      rescanBtn.textContent = "Scanning…";
      try {
        catalog = await rescanPlugins();
        renderList();
      } finally {
        rescanBtn.disabled = false;
        rescanBtn.textContent = "↻ Rescan AU / VST3";
      }
    });

    renderCats();
    renderList();
    window.setTimeout(() => qInput.focus(), 30);
  }, true, "rigfoundry.modal.plugins");
}

// ---- 2. Audio & Engine Settings Modal ----
export function openAudioSettingsModal(initialState: FullStateDto) {
  let devices = initialState.audio_devices;
  const cfg = initialState.config;

  openModalShell("Audio Interface & Engine Settings", (body, close) => {
    const modalBox = body.closest<HTMLElement>(".modal-box");
    if (modalBox) {
      modalBox.style.width = "min(680px, 95vw)";
    }

    const loadDevices = async (notify = false) => {
      try {
        devices = await getAudioDevices();
        renderForm();
        if (notify) showToast("Refreshed audio devices", true);
      } catch {
        // toast already shown
      }
    };

    const renderForm = () => {
      const restoreScroll = beginModalRender(body);
      const inOpts = [
        `<option value="">None (Disabled — Won't Touch Mic/Bluetooth)</option>`,
        ...devices.inputs.map(
          (d) => `<option value="${escapeHtml(d.name)}" ${cfg.input_device === d.name ? "selected" : ""}>${escapeHtml(d.name)} (${d.channels} ch)${d.is_default ? " [default]" : ""}</option>`,
        ),
      ].join("");
      const outOpts = [
        `<option value="">None (Standby — Audio Stopped)</option>`,
        ...devices.outputs.map(
          (d) => `<option value="${escapeHtml(d.name)}" ${cfg.output_device === d.name ? "selected" : ""}>${escapeHtml(d.name)} (${d.channels} ch)${d.is_default ? " [default]" : ""}</option>`,
        ),
      ].join("");

      const curPeriods = Math.max(2, Math.min(4, cfg.periods ?? 2));
      const isDirectAlsaName = (name: string | null | undefined) =>
        !!name && (name.startsWith("Direct ALSA:") || name.startsWith("hw:"));
      const showPeriodsInitially =
        isDirectAlsaName(cfg.output_device) ||
        devices.outputs.some((d) => isDirectAlsaName(d.name));

      body.innerHTML = `
        <div style="font-size:12px;color:var(--muted);background:var(--panel-2);border:1px solid var(--line);border-radius:8px;padding:9px 11px;line-height:1.45">
          RigFoundry only opens the specific interfaces you choose here — it will never silently grab your system default microphone or Bluetooth headset.
        </div>
        <div style="display:flex;flex-direction:column;gap:12px;min-width:0">
          <label style="display:flex;flex-direction:column;gap:5px;min-width:0">
            <span class="label-xs">Audio Input (Guitar Interface)</span>
            <select class="select-field" id="audIn" style="width:100%">${inOpts}</select>
          </label>
          <label style="display:flex;flex-direction:column;gap:5px;min-width:0">
            <span class="label-xs">Audio Output (Monitors / Headphones)</span>
            <select class="select-field" id="audOut" style="width:100%">${outOpts}</select>
          </label>
          <div style="display:grid;grid-template-columns:repeat(auto-fit, minmax(150px, 1fr));gap:12px;min-width:0">
            <label style="display:flex;flex-direction:column;gap:5px;min-width:0">
              <span class="label-xs">Input Channel (Hi-Z Guitar)</span>
              <select class="select-field" id="audCh" style="width:100%">
                ${[0, 1, 2, 3, 4, 5, 6, 7].map((c) => `<option value="${c}" ${cfg.input_channel === c ? "selected" : ""}>Input Ch ${c + 1}</option>`).join("")}
              </select>
            </label>
            <label style="display:flex;flex-direction:column;gap:5px;min-width:0">
              <span class="label-xs">Sample Rate</span>
              <select class="select-field" id="audSr" style="width:100%">
                ${[44100, 48000, 88200, 96000].map((r) => `<option value="${r}" ${cfg.sample_rate === r ? "selected" : ""}>${(r / 1000).toFixed(1)} kHz</option>`).join("")}
              </select>
            </label>
            <label style="display:flex;flex-direction:column;gap:5px;min-width:0">
              <span class="label-xs">Buffer Size (Lower = Less Latency)</span>
              <select class="select-field" id="audBs" style="width:100%">
                ${[32, 64, 128, 256, 512].map((b) => `<option value="${b}" ${cfg.buffer_size === b ? "selected" : ""}>${b} samples (~${(((b * curPeriods) / cfg.sample_rate) * 1000).toFixed(1)} ms)</option>`).join("")}
              </select>
            </label>
            ${
              showPeriodsInitially
                ? `<label id="audPeriodsWrap" style="display:flex;flex-direction:column;gap:5px;min-width:0">
                    <span class="label-xs">ALSA Periods (Direct ALSA)</span>
                    <select class="select-field" id="audPeriods" style="width:100%" title="Number of hardware periods per buffer for Linux Direct ALSA (2 = lowest latency, 3 = balanced for 64 smp)">
                      <option value="2" ${curPeriods === 2 ? "selected" : ""}>2 periods (Lowest Latency)</option>
                      <option value="3" ${curPeriods === 3 ? "selected" : ""}>3 periods (Balanced)</option>
                      <option value="4" ${curPeriods === 4 ? "selected" : ""}>4 periods (Extra Margin)</option>
                    </select>
                  </label>`
                : ""
            }
          </div>
        </div>
        <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;margin-top:8px;flex-wrap:wrap">
          <div style="display:flex;gap:8px;flex-wrap:wrap">
            <button type="button" class="btn" id="audRefresh">↻ Refresh Devices</button>
            <button type="button" class="btn" id="audRestart" title="Tear down and re-open audio streams">↻ Restart Audio</button>
            <button type="button" class="btn danger" id="audStop">Stop Audio</button>
            <button type="button" class="btn danger" id="audRestartApp" title="Restart the RigFoundry server/app process">⟳ Restart App</button>
          </div>
          <div style="display:flex;gap:8px;flex-wrap:wrap">
            <button type="button" class="btn" data-cancel>Cancel</button>
            <button type="button" class="btn primary" id="audApply">Apply &amp; Start Audio</button>
          </div>
        </div>
      `;

      body.querySelector("[data-cancel]")?.addEventListener("click", close);
      body.querySelector("#audRefresh")?.addEventListener("click", () => loadDevices(true));
      body.querySelector("#audRestart")?.addEventListener("click", async () => {
        showToast("Restarting audio engine…", true);
        await restartAudioEngine();
        close();
      });
      body.querySelector("#audStop")?.addEventListener("click", async () => {
        await apiPost("/api/audio/stop");
        close();
      });
      body.querySelector("#audRestartApp")?.addEventListener("click", () => {
        close();
        openConfirmModal(
          "Restart RigFoundry",
          "Restart the RigFoundry server/app cleanly? Audio will pause briefly while it reconnects.",
          { confirmText: "Restart", danger: true },
          () => restartRigFoundry(),
        );
      });
      const updateLatencyLabels = () => {
        const srVal = parseInt((body.querySelector("#audSr") as HTMLSelectElement).value, 10) || 48000;
        const outVal = (body.querySelector("#audOut") as HTMLSelectElement).value;
        const perSel = body.querySelector("#audPeriods") as HTMLSelectElement | null;
        const perWrap = body.querySelector("#audPeriodsWrap") as HTMLElement | null;
        const direct = isDirectAlsaName(outVal);
        if (perWrap) perWrap.style.opacity = direct ? "1" : "0.45";
        if (perSel) perSel.disabled = !direct;
        const pVal = direct && perSel ? parseInt(perSel.value, 10) || 2 : 2;
        const bsSel = body.querySelector("#audBs") as HTMLSelectElement;
        for (const opt of Array.from(bsSel.options)) {
          const b = parseInt(opt.value, 10);
          opt.textContent = `${b} samples (~${(((b * pVal) / srVal) * 1000).toFixed(1)} ms)`;
        }
      };
      body.querySelector("#audOut")?.addEventListener("change", updateLatencyLabels);
      body.querySelector("#audSr")?.addEventListener("change", updateLatencyLabels);
      body.querySelector("#audPeriods")?.addEventListener("change", updateLatencyLabels);
      updateLatencyLabels();

      body.querySelector("#audApply")?.addEventListener("click", async () => {
        const input_device = (body.querySelector("#audIn") as HTMLSelectElement).value || null;
        const output_device = (body.querySelector("#audOut") as HTMLSelectElement).value || null;
        const input_channel = parseInt((body.querySelector("#audCh") as HTMLSelectElement).value, 10);
        const sample_rate = parseInt((body.querySelector("#audSr") as HTMLSelectElement).value, 10);
        const buffer_size = parseInt((body.querySelector("#audBs") as HTMLSelectElement).value, 10);
        const perSel = body.querySelector("#audPeriods") as HTMLSelectElement | null;
        const periods = perSel ? parseInt(perSel.value, 10) || 2 : curPeriods;
        await apiPost("/api/audio/config", { input_device, output_device, input_channel, sample_rate, buffer_size, periods });
        close();
      });
      restoreScroll();
    };

    renderForm();
    loadDevices(false);
  }, false);
}

// ---- 3. Global 4-Band Parametric EQ Modal ----
let globalEqModalOpen = false;
let activeSpectrumSink: ((bins: number[] | undefined) => void) | null = null;

export function isGlobalEqOpen(): boolean {
  return globalEqModalOpen;
}

export function updateGlobalEqSpectrum(bins: number[] | undefined) {
  activeSpectrumSink?.(bins);
}

const BUILTIN_EQ_PRESETS: GlobalEqPreset[] = [
  {
    id: "builtin:frfr_cut",
    name: "FRFR Stage Cut",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_cut", freq_hz: 80, gain_db: 0, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 260, gain_db: -1.5, q: 1.2 },
        { enabled: true, mode: "peak", freq_hz: 2400, gain_db: 1.5, q: 1.0 },
        { enabled: true, mode: "high_cut", freq_hz: 8500, gain_db: 0, q: 0.7 },
      ],
    },
  },
  {
    id: "builtin:room_boom",
    name: "Room Boom Trim",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_cut", freq_hz: 75, gain_db: 0, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 145, gain_db: -3.5, q: 2.4 },
        { enabled: true, mode: "peak", freq_hz: 1800, gain_db: 1.5, q: 1.1 },
        { enabled: true, mode: "high_shelf", freq_hz: 6000, gain_db: 0.5, q: 0.7 },
      ],
    },
  },
  {
    id: "builtin:bedroom_fm",
    name: "Bedroom Fletcher-Munson",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_shelf", freq_hz: 110, gain_db: 3.0, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 550, gain_db: -1.5, q: 0.9 },
        { enabled: true, mode: "peak", freq_hz: 3500, gain_db: 1.5, q: 1.0 },
        { enabled: true, mode: "high_shelf", freq_hz: 6500, gain_db: 2.5, q: 0.7 },
      ],
    },
  },
  {
    id: "builtin:lead_cut",
    name: "Cut Through Mix (Lead)",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_cut", freq_hz: 100, gain_db: 0, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 320, gain_db: -2.0, q: 1.3 },
        { enabled: true, mode: "peak", freq_hz: 1400, gain_db: 3.0, q: 1.2 },
        { enabled: true, mode: "high_cut", freq_hz: 9500, gain_db: 0, q: 0.7 },
      ],
    },
  },
  {
    id: "builtin:acoustic_warmth",
    name: "Acoustic / Clean Warmth",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_shelf", freq_hz: 120, gain_db: 1.5, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 380, gain_db: -2.0, q: 1.8 },
        { enabled: true, mode: "peak", freq_hz: 3200, gain_db: 2.0, q: 1.0 },
        { enabled: true, mode: "high_shelf", freq_hz: 8000, gain_db: 2.5, q: 0.7 },
      ],
    },
  },
  {
    id: "builtin:flat",
    name: "Studio Flat",
    eq: {
      enabled: true,
      master_gain_db: 0,
      bands: [
        { enabled: true, mode: "low_shelf", freq_hz: 100, gain_db: 0, q: 0.7 },
        { enabled: true, mode: "peak", freq_hz: 400, gain_db: 0, q: 1.0 },
        { enabled: true, mode: "peak", freq_hz: 1600, gain_db: 0, q: 1.0 },
        { enabled: true, mode: "high_shelf", freq_hz: 5500, gain_db: 0, q: 0.7 },
      ],
    },
  },
];

export function openGlobalEqModal(state: FullStateDto) {
  const eq: GlobalEqConfig = JSON.parse(JSON.stringify(state.config.global_eq));
  const initialSnapshot: GlobalEqConfig = JSON.parse(JSON.stringify(eq));
  let compareOriginal = false;
  let editedBeforeCompare: GlobalEqConfig | null = null;
  const sr = state.config.sample_rate || 48000;

  const BAND_COLORS = ["#38bdf8", "#f59e0b", "#a855f7", "#ec4899"];
  const MODE_OPTIONS: [string, string, string][] = [
    ["low_cut", "Low Cut", "LC"],
    ["low_shelf", "Low Shelf", "LS"],
    ["peak", "Peak", "PK"],
    ["high_shelf", "High Shelf", "HS"],
    ["high_cut", "High Cut", "HC"],
  ];
  const MODE_LABEL: Record<string, string> = Object.fromEntries(MODE_OPTIONS.map(([v, l]) => [v, l]));
  const FREQ_SLIDER_MIN = 20;
  const FREQ_SLIDER_MAX = 18000;
  const LN_MIN = Math.log(FREQ_SLIDER_MIN);
  const LN_MAX = Math.log(FREQ_SLIDER_MAX);

  const freqToSlider = (f: number) =>
    Math.round(((Math.log(Math.max(FREQ_SLIDER_MIN, Math.min(FREQ_SLIDER_MAX, f))) - LN_MIN) / (LN_MAX - LN_MIN)) * 1000);
  const snapFreq = (f: number) => snapEqFreq(f, FREQ_SLIDER_MIN, FREQ_SLIDER_MAX);
  const sliderToFreq = (v: number) => snapFreq(Math.exp(LN_MIN + (Math.max(0, Math.min(1000, v)) / 1000) * (LN_MAX - LN_MIN)));
  const fmtFreq = fmtEqFreq;
  const fmtDb = fmtEqDb;
  const isCutMode = (mode: string) => mode === "low_cut" || mode === "high_cut";

  // High-detail SVG plot geometry with selectable vertical dB zoom
  const W = 760, H = 264;
  const padL = 40, padR = 36, padT = 22, padB = 26;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const fPlotMin = Math.log(20);
  const fPlotMax = Math.log(20000);
  let dbRange = 18; // selectable: 6, 12, 18, 24 dB
  const toX = (f: number) => padL + ((Math.log(Math.max(20, Math.min(20000, f))) - fPlotMin) / (fPlotMax - fPlotMin)) * plotW;
  const fromX = (x: number) => Math.exp(fPlotMin + Math.max(0, Math.min(1, (x - padL) / plotW)) * (fPlotMax - fPlotMin));
  const toY = (db: number) => padT + ((dbRange - Math.max(-dbRange, Math.min(dbRange, db))) / (2 * dbRange)) * plotH;
  const fromY = (y: number) => dbRange - Math.max(0, Math.min(1, (y - padT) / plotH)) * (2 * dbRange);
  const zeroY = toY(0);

  // Precompute 240 log-spaced frequencies across 20 Hz .. 20 kHz for razor-sharp curves
  const CURVE_N = 240;
  const curveFreqs: number[] = [];
  const curveXs: number[] = [];
  for (let i = 0; i < CURVE_N; i++) {
    const t = i / (CURVE_N - 1);
    const f = Math.exp(fPlotMin + t * (fPlotMax - fPlotMin));
    curveFreqs.push(f);
    curveXs.push(padL + t * plotW);
  }

  // Strictly ordered, coalesced live + commit API pusher (never drops final state or races out of order)
  let inFlight = false;
  let pendingLive = false;
  let pendingCommit = false;
  let dirtyUncommitted = false;
  let wheelCommitTimer: number | null = null;
  let keyHandler: ((ke: KeyboardEvent) => void) | null = null;

  const setEqOpenHighlight = (open: boolean) => {
    globalEqModalOpen = open;
    for (const id of ["eqBtn", "perfEq"]) {
      const btn = document.getElementById(id);
      if (btn) btn.classList.toggle("active-pill", open);
    }
  };

  const syncToolbarPills = () => {
    state.config.global_eq = JSON.parse(JSON.stringify(eq));
    for (const id of ["eqBtn", "perfEq"]) {
      const btn = document.getElementById(id);
      if (btn) btn.title = `Global 4-Band Parametric EQ (${eq.enabled ? "On" : "Off"})`;
    }
  };

  let rtaEnabled = true;
  let rtaPeakHold: number[] = [];
  let userPresets: GlobalEqPreset[] = JSON.parse(JSON.stringify(state.config.global_eq_presets || []));
  let selectedPresetId = "";

  setEqOpenHighlight(true);
  apiPost("/api/audio/spectrum", { active: true }).catch(() => {});

  const flushPush = () => {
    if (inFlight) return;
    if (!pendingLive && !pendingCommit) return;
    const commit = pendingCommit;
    pendingLive = false;
    pendingCommit = false;
    inFlight = true;
    if (commit) dirtyUncommitted = false;
    const payload: GlobalEqConfig = JSON.parse(JSON.stringify(eq));
    apiPost(commit ? "/api/io/global-eq" : "/api/io/global-eq?live=1", payload)
      .catch(() => {})
      .finally(() => {
        inFlight = false;
        if (pendingLive || pendingCommit) flushPush();
      });
  };

  const pushLive = () => {
    dirtyUncommitted = true;
    syncToolbarPills();
    pendingLive = true;
    flushPush();
  };

  const pushCommit = () => {
    if (wheelCommitTimer !== null) {
      window.clearTimeout(wheelCommitTimer);
      wheelCommitTimer = null;
    }
    syncToolbarPills();
    pendingCommit = true;
    flushPush();
  };

  const scheduleWheelCommit = () => {
    if (wheelCommitTimer !== null) window.clearTimeout(wheelCommitTimer);
    wheelCommitTimer = window.setTimeout(() => {
      wheelCommitTimer = null;
      pushCommit();
    }, 250);
  };

  openModalShell(
    "Global 4-Band Parametric EQ",
    (body) => {
      const majorFreqs: [number, string][] = [
        [20, "20"],
        [30, "30"],
        [50, "50"],
        [100, "100"],
        [200, "200"],
        [300, "300"],
        [500, "500"],
        [1000, "1k"],
        [2000, "2k"],
        [3000, "3k"],
        [5000, "5k"],
        [10000, "10k"],
        [20000, "20k"],
      ];
      const minorFreqs = [40, 60, 70, 80, 90, 150, 250, 400, 600, 700, 800, 900, 1500, 2500, 4000, 6000, 7000, 8000, 9000, 15000];
      const toneZones: [number, number, string][] = [
        [20, 60, "SUB"],
        [60, 180, "LOW"],
        [180, 500, "WARMTH"],
        [500, 1800, "MID"],
        [1800, 5500, "PRESENCE"],
        [5500, 20000, "AIR"],
      ];
      const rtaTicks = [-12, -24, -36, -48, -60, -72];

      body.innerHTML = `
        <div class="eq-topbar">
          <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
            <button type="button" class="btn" id="eqToggle"></button>
            <button type="button" class="btn active-pill" id="eqRtaBtn" title="Toggle live post-EQ FFT spectrum analyzer &amp; peak hold">RTA: ON</button>
            <button type="button" class="btn" id="eqCompareBtn" title="A/B compare your edits against the EQ when opened" style="padding:5px 9px;font-size:12px">A/B</button>
            <div class="eq-master-ctrl" title="Drag for realtime level (double-click to reset to 0.0 dB)">
              <span class="label-xs">Master</span>
              <input type="range" id="eqMaster" min="-12" max="12" step="0.1" value="${eq.master_gain_db}" style="width:104px;accent-color:var(--accent)" />
              <strong id="eqMasterVal" style="min-width:52px;font-variant-numeric:tabular-nums"></strong>
            </div>
          </div>
          <div class="eq-preset-bar">
            <select class="select-field" id="eqPresetSel" title="Load a built-in or saved Global EQ preset" style="padding:5px 8px;font-size:12px;max-width:190px"></select>
            <button type="button" class="btn" id="eqPresetSave" style="padding:5px 8px;font-size:12px">Save…</button>
            <button type="button" class="btn danger" id="eqPresetDel" style="padding:5px 8px;font-size:12px" disabled title="Delete selected custom preset">Del</button>
            <button type="button" class="btn" id="eqReset" style="padding:5px 8px;font-size:12px">Flat</button>
          </div>
        </div>
        <div class="eq-graph-toolbar">
          <div class="eq-scale-group" title="Vertical dB zoom range">
            <span class="label-xs">Scale</span>
            ${[6, 12, 18, 24]
              .map(
                (r) =>
                  `<button type="button" class="btn eq-scale-btn ${r === dbRange ? "active-pill" : ""}" data-db-scale="${r}">±${r} dB</button>`,
              )
              .join("")}
          </div>
          <span class="eq-cursor-hud" id="eqCursorHud">Drag nodes · Drag diamond handles / scroll for Q · Right-click node: shape · Dbl-click plot: place</span>
        </div>
        <svg class="eq-svg eq-svg-tall" id="eqSvg" viewBox="0 0 ${W} ${H}">
          <defs>
            <clipPath id="eqPlotClip">
              <rect x="${padL}" y="${padT}" width="${plotW}" height="${plotH}" />
            </clipPath>
            <linearGradient id="eqRtaFill" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.34" />
              <stop offset="65%" stop-color="#38bdf8" stop-opacity="0.11" />
              <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.01" />
            </linearGradient>
            <linearGradient id="eqFillOn" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="#3ddc97" stop-opacity="0.26" />
              <stop offset="100%" stop-color="#3ddc97" stop-opacity="0.02" />
            </linearGradient>
            <linearGradient id="eqFillOff" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="#7c8594" stop-opacity="0.16" />
              <stop offset="100%" stop-color="#7c8594" stop-opacity="0.02" />
            </linearGradient>
          </defs>
          <rect x="${padL}" y="${padT}" width="${plotW}" height="${plotH}" fill="#0a0c10" stroke="#1e232a" stroke-width="1" rx="4" />
          ${toneZones
            .map(([f1, f2, lbl]) => {
              const cx = (toX(f1) + toX(f2)) * 0.5;
              return `<text x="${cx.toFixed(1)}" y="${padT - 6}" fill="#5b6474" font-size="8.5" font-weight="700" letter-spacing="0.09em" text-anchor="middle">${lbl}</text>`;
            })
            .join("")}
          ${minorFreqs
            .map(
              (f) =>
                `<line x1="${toX(f).toFixed(1)}" y1="${padT}" x2="${toX(f).toFixed(1)}" y2="${padT + plotH}" stroke="#14181f" stroke-width="0.75" />`,
            )
            .join("")}
          ${majorFreqs
            .map(
              ([f, lbl]) => `
              <line x1="${toX(f).toFixed(1)}" y1="${padT}" x2="${toX(f).toFixed(1)}" y2="${padT + plotH}" stroke="#1f2530" stroke-width="1" />
              <text x="${toX(f).toFixed(1)}" y="${H - 8}" fill="#768090" font-size="9.5" text-anchor="middle">${lbl}</text>`,
            )
            .join("")}
          <g data-db-grid></g>
          <g data-rta-axis>
            ${rtaTicks
              .map((db) => {
                const norm = (db - -84) / (-6 - -84);
                const y = padT + plotH - norm * plotH;
                return `<text x="${padL + plotW + 5}" y="${(y + 3).toFixed(1)}" fill="#4c647a" font-size="8.5" text-anchor="start">${db}</text>`;
              })
              .join("")}
          </g>
          <g clip-path="url(#eqPlotClip)">
            <path data-rta-fill fill="url(#eqRtaFill)" />
            <path data-rta-peak fill="none" stroke="#38bdf8" stroke-width="0.9" stroke-opacity="0.34" stroke-dasharray="2 2" />
            <path data-rta-line fill="none" stroke="#38bdf8" stroke-width="1.25" stroke-opacity="0.58" stroke-linejoin="round" />
            ${eq.bands
              .map(
                (_, i) =>
                  `<path data-band-fill="${i}" fill="${BAND_COLORS[i]}" fill-opacity="0.11" style="display:none" />
                   <path data-band-curve="${i}" fill="none" stroke="${BAND_COLORS[i]}" stroke-width="1.35" stroke-opacity="0.45" />`,
              )
              .join("")}
            <path data-total-fill fill="url(#eqFillOn)" />
            <path data-total-curve fill="none" stroke="#3ddc97" stroke-width="2.6" stroke-linejoin="round" stroke-linecap="round" />
            <line data-sel-stem y1="${padT}" y2="${padT + plotH}" stroke-width="1" stroke-opacity="0.32" stroke-dasharray="3 3" style="pointer-events:none" />
            <line data-q-span stroke-width="1.3" stroke-opacity="0.65" stroke-dasharray="3 2" style="pointer-events:none" />
            <line data-cross-x y1="${padT}" y2="${padT + plotH}" stroke="#94a3b8" stroke-width="0.8" stroke-opacity="0.28" stroke-dasharray="2 3" style="display:none;pointer-events:none" />
            <line data-cross-y x1="${padL}" x2="${padL + plotW}" stroke="#94a3b8" stroke-width="0.8" stroke-opacity="0.28" stroke-dasharray="2 3" style="display:none;pointer-events:none" />
          </g>
          <g data-bypass-badge style="display:none;pointer-events:none">
            <rect x="${padL + plotW - 84}" y="${padT + 8}" width="76" height="20" rx="10" fill="#1d2128" stroke="#47505f" stroke-width="1" />
            <text x="${padL + plotW - 46}" y="${padT + 21.5}" fill="#9ca5b4" font-size="10" font-weight="700" text-anchor="middle" letter-spacing="0.06em">BYPASSED</text>
          </g>
          <g data-q-handles>
            <g class="eq-q-handle" data-eq-q-side="left" style="cursor:ew-resize">
              <circle r="10" fill="transparent" />
              <rect x="-4" y="-4" width="8" height="8" transform="rotate(45)" fill="#0f1217" stroke="#38bdf8" stroke-width="1.7" />
            </g>
            <g class="eq-q-handle" data-eq-q-side="right" style="cursor:ew-resize">
              <circle r="10" fill="transparent" />
              <rect x="-4" y="-4" width="8" height="8" transform="rotate(45)" fill="#0f1217" stroke="#38bdf8" stroke-width="1.7" />
            </g>
          </g>
          <g data-eq-nodes>
            ${eq.bands
              .map(
                (_, i) => `
                <g class="eq-node" data-eq-node="${i}" style="cursor:grab">
                  <circle class="eq-node-halo" r="14" fill="${BAND_COLORS[i]}" fill-opacity="0.14" />
                  <circle class="eq-node-dot" r="8.5" fill="#111419" stroke="${BAND_COLORS[i]}" stroke-width="2.2" />
                  <text class="eq-node-num" y="3.5" fill="#f3f5f8" font-size="10" font-weight="700" text-anchor="middle" style="pointer-events:none">${i + 1}</text>
                </g>`,
              )
              .join("")}
          </g>
          <g data-eq-callout style="display:none;pointer-events:none">
            <rect data-callout-bg rx="5" fill="#10141c" fill-opacity="0.95" stroke="#384354" stroke-width="1" />
            <text data-callout-txt fill="#eef3fa" font-size="10.5" font-weight="600"></text>
          </g>
        </svg>
        <div class="eq-quick-bar" id="eqQuickBar">
          <div style="display:flex;align-items:center;gap:5px;flex-wrap:wrap">
            <span class="label-xs">Band</span>
            ${eq.bands
              .map(
                (_, i) =>
                  `<button type="button" class="btn eq-band-pill" data-select-band="${i}" style="--band-clr:${BAND_COLORS[i]}">${i + 1}</button>`,
              )
              .join("")}
          </div>
          <div style="display:flex;align-items:center;gap:4px;flex-wrap:wrap" id="eqQuickModes">
            ${MODE_OPTIONS.map(
              ([val, lbl]) =>
                `<button type="button" class="btn eq-mode-pill" data-quick-mode="${val}">${lbl}</button>`,
            ).join("")}
          </div>
          <div style="display:flex;align-items:center;gap:6px;margin-left:auto">
            <button type="button" class="btn" id="eqQuickBypass" style="padding:3px 9px;font-size:11px">ON</button>
            <button type="button" class="btn" id="eqQuickResetBand" style="padding:3px 9px;font-size:11px" title="Reset selected band gain and Q">Reset Band</button>
          </div>
        </div>
        <div class="eq-bands-grid">
          ${eq.bands
            .map(
              (b, i) => `
              <div class="eq-band-card" data-band="${i}" style="border-top:3px solid ${BAND_COLORS[i]}">
                <div style="display:flex;justify-content:space-between;align-items:center;gap:6px">
                  <div style="display:flex;align-items:center;gap:6px">
                    <span class="eq-band-dot" style="background:${BAND_COLORS[i]}">${i + 1}</span>
                    <button type="button" class="btn eq-band-toggle" data-band-toggle="${i}" title="Enable or bypass Band ${i + 1}"></button>
                  </div>
                  <select class="select-field" data-f="mode" style="padding:3px 6px;font-size:11px">
                    ${MODE_OPTIONS.map(([val, lbl]) => `<option value="${val}" ${b.mode === val ? "selected" : ""}>${lbl}</option>`).join("")}
                  </select>
                </div>
                <div class="eq-slider-row">
                  <span class="eq-slider-hdr"><span>Freq</span><strong data-val="freq_hz"></strong></span>
                  <input type="range" data-f="freq_hz" min="0" max="1000" step="1" value="${freqToSlider(b.freq_hz)}" style="width:100%;accent-color:${BAND_COLORS[i]}" />
                </div>
                <div class="eq-slider-row" data-gain-row>
                  <span class="eq-slider-hdr"><span>Gain</span><strong data-val="gain_db"></strong></span>
                  <input type="range" data-f="gain_db" min="-15" max="15" step="0.1" value="${b.gain_db}" style="width:100%;accent-color:${BAND_COLORS[i]}" />
                </div>
                <div class="eq-slider-row">
                  <span class="eq-slider-hdr"><span>Q</span><strong data-val="q"></strong></span>
                  <input type="range" data-f="q" min="0.3" max="6" step="0.05" value="${b.q}" style="width:100%;accent-color:${BAND_COLORS[i]}" />
                </div>
              </div>`,
            )
            .join("")}
        </div>
      `;

      const svg = body.querySelector("#eqSvg") as SVGSVGElement;
      const toggleBtn = body.querySelector("#eqToggle") as HTMLButtonElement;
      const rtaBtn = body.querySelector("#eqRtaBtn") as HTMLButtonElement;
      const compareBtn = body.querySelector("#eqCompareBtn") as HTMLButtonElement;
      const presetSel = body.querySelector("#eqPresetSel") as HTMLSelectElement;
      const presetSaveBtn = body.querySelector("#eqPresetSave") as HTMLButtonElement;
      const presetDelBtn = body.querySelector("#eqPresetDel") as HTMLButtonElement;
      const masterInp = body.querySelector("#eqMaster") as HTMLInputElement;
      const masterVal = body.querySelector("#eqMasterVal") as HTMLElement;
      const cursorHud = body.querySelector("#eqCursorHud") as HTMLElement;
      const dbGridG = svg.querySelector("[data-db-grid]") as SVGGElement;
      const rtaAxisG = svg.querySelector("[data-rta-axis]") as SVGGElement;
      const rtaFillEl = svg.querySelector("[data-rta-fill]") as SVGPathElement;
      const rtaPeakEl = svg.querySelector("[data-rta-peak]") as SVGPathElement;
      const rtaLineEl = svg.querySelector("[data-rta-line]") as SVGPathElement;
      const totalCurveEl = svg.querySelector("[data-total-curve]") as SVGPathElement;
      const totalFillEl = svg.querySelector("[data-total-fill]") as SVGPathElement;
      const bypassBadgeEl = svg.querySelector("[data-bypass-badge]") as SVGGElement;
      const selStemEl = svg.querySelector("[data-sel-stem]") as SVGLineElement;
      const qSpanEl = svg.querySelector("[data-q-span]") as SVGLineElement;
      const qLeftEl = svg.querySelector('[data-eq-q-side="left"]') as SVGGElement;
      const qRightEl = svg.querySelector('[data-eq-q-side="right"]') as SVGGElement;
      const crossX = svg.querySelector("[data-cross-x]") as SVGLineElement;
      const crossY = svg.querySelector("[data-cross-y]") as SVGLineElement;
      const calloutG = svg.querySelector("[data-eq-callout]") as SVGGElement;
      const calloutBg = calloutG.querySelector("[data-callout-bg]") as SVGRectElement;
      const calloutTxt = calloutG.querySelector("[data-callout-txt]") as SVGTextElement;
      const bandCurveEls = eq.bands.map((_, i) => svg.querySelector(`[data-band-curve="${i}"]`) as SVGPathElement);
      const bandFillEls = eq.bands.map((_, i) => svg.querySelector(`[data-band-fill="${i}"]`) as SVGPathElement);
      const nodeEls = eq.bands.map((_, i) => svg.querySelector(`[data-eq-node="${i}"]`) as SVGGElement);
      const cardEls = eq.bands.map((_, i) => body.querySelector(`[data-band="${i}"]`) as HTMLElement);
      const scaleBtns = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-db-scale]"));
      const bandPills = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-select-band]"));
      const modePills = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-quick-mode]"));
      const quickBypassBtn = body.querySelector("#eqQuickBypass") as HTMLButtonElement;
      const quickResetBandBtn = body.querySelector("#eqQuickResetBand") as HTMLButtonElement;

      const defaultHint = "Drag nodes · Drag diamond handles / scroll for Q · Right-click node: shape · Dbl-click plot: place · Arrows: nudge";
      cursorHud.textContent = defaultHint;

      const renderDbGrid = () => {
        const step = dbRange <= 6 ? 2 : dbRange <= 12 ? 3 : 6;
        const dbs: number[] = [];
        for (let d = dbRange - step; d >= -(dbRange - step); d -= step) {
          dbs.push(d);
        }
        dbGridG.innerHTML = dbs
          .map(
            (db) => `
            <line x1="${padL}" y1="${toY(db).toFixed(1)}" x2="${padL + plotW}" y2="${toY(db).toFixed(1)}"
              stroke="${db === 0 ? "#3c4654" : "#1a1f28"}" stroke-width="${db === 0 ? "1.25" : "0.95"}" ${db === 0 ? 'stroke-dasharray="4 4"' : ""} />
            <text x="${padL - 6}" y="${(toY(db) + 3.5).toFixed(1)}" fill="${db === 0 ? "#9ca6b6" : "#6e7785"}" font-size="9.5" text-anchor="end">${db > 0 ? `+${db}` : db}</text>`,
          )
          .join("");
      };
      renderDbGrid();

      const bottomY = padT + plotH;
      const renderSpectrum = (bins: number[] | undefined) => {
        rtaAxisG.style.display = rtaEnabled ? "" : "none";
        if (!rtaEnabled || !bins || bins.length < 2) {
          rtaFillEl.setAttribute("d", "");
          rtaLineEl.setAttribute("d", "");
          rtaPeakEl.setAttribute("d", "");
          rtaPeakHold = [];
          return;
        }
        const n = bins.length;
        if (rtaPeakHold.length !== n) {
          rtaPeakHold = bins.slice();
        } else {
          for (let i = 0; i < n; i++) {
            rtaPeakHold[i] = Math.max(bins[i], rtaPeakHold[i] - 0.55);
          }
        }
        const dbFloor = -84;
        const dbCeil = -6;
        const pts: string[] = new Array(n);
        const peakPts: string[] = new Array(n);
        for (let i = 0; i < n; i++) {
          const x = padL + (i / (n - 1)) * plotW;
          const norm = Math.max(0, Math.min(1, (bins[i] - dbFloor) / (dbCeil - dbFloor)));
          const y = bottomY - norm * plotH;
          pts[i] = `${i === 0 ? "M" : "L"} ${x.toFixed(1)} ${y.toFixed(1)}`;
          const pNorm = Math.max(0, Math.min(1, (rtaPeakHold[i] - dbFloor) / (dbCeil - dbFloor)));
          const py = bottomY - pNorm * plotH;
          peakPts[i] = `${i === 0 ? "M" : "L"} ${x.toFixed(1)} ${py.toFixed(1)}`;
        }
        const lineD = pts.join(" ");
        rtaLineEl.setAttribute("d", lineD);
        rtaPeakEl.setAttribute("d", peakPts.join(" "));
        rtaFillEl.setAttribute(
          "d",
          `${lineD} L ${(padL + plotW).toFixed(1)} ${bottomY.toFixed(1)} L ${padL.toFixed(1)} ${bottomY.toFixed(1)} Z`,
        );
      };
      activeSpectrumSink = renderSpectrum;

      const renderPresetSelect = () => {
        const userOpts = userPresets
          .map(
            (p) =>
              `<option value="${escapeHtml(p.id)}" ${selectedPresetId === p.id ? "selected" : ""}>${escapeHtml(p.name)}</option>`,
          )
          .join("");
        const builtinOpts = BUILTIN_EQ_PRESETS.map(
          (p) =>
            `<option value="${escapeHtml(p.id)}" ${selectedPresetId === p.id ? "selected" : ""}>${escapeHtml(p.name)}</option>`,
        ).join("");
        presetSel.innerHTML = `
          <option value="">EQ Presets…</option>
          ${userPresets.length > 0 ? `<optgroup label="Saved Presets">${userOpts}</optgroup>` : ""}
          <optgroup label="Built-in Presets">${builtinOpts}</optgroup>
        `;
        presetSel.value = selectedPresetId;
        const isUserSelected = userPresets.some((p) => p.id === selectedPresetId);
        presetDelBtn.disabled = !isUserSelected;
      };
      renderPresetSelect();

      scaleBtns.forEach((btn) => {
        btn.addEventListener("click", () => {
          dbRange = parseInt(btn.dataset.dbScale || "18", 10);
          scaleBtns.forEach((b) => b.classList.toggle("active-pill", b === btn));
          renderDbGrid();
          updateVisuals();
        });
      });

      rtaBtn.addEventListener("click", () => {
        rtaEnabled = !rtaEnabled;
        rtaBtn.textContent = rtaEnabled ? "RTA: ON" : "RTA: OFF";
        rtaBtn.classList.toggle("active-pill", rtaEnabled);
        apiPost("/api/audio/spectrum", { active: rtaEnabled }).catch(() => {});
        if (!rtaEnabled) renderSpectrum(undefined);
      });

      compareBtn.addEventListener("click", () => {
        if (!compareOriginal) {
          editedBeforeCompare = JSON.parse(JSON.stringify(eq));
          eq.enabled = initialSnapshot.enabled;
          eq.master_gain_db = initialSnapshot.master_gain_db;
          for (let i = 0; i < 4; i++) eq.bands[i] = { ...initialSnapshot.bands[i] };
          compareOriginal = true;
        } else if (editedBeforeCompare) {
          eq.enabled = editedBeforeCompare.enabled;
          eq.master_gain_db = editedBeforeCompare.master_gain_db;
          for (let i = 0; i < 4; i++) eq.bands[i] = { ...editedBeforeCompare.bands[i] };
          compareOriginal = false;
        }
        updateVisuals();
        pushCommit();
      });

      presetSel.addEventListener("change", () => {
        const id = presetSel.value;
        selectedPresetId = id;
        const found =
          userPresets.find((p) => p.id === id) ||
          BUILTIN_EQ_PRESETS.find((p) => p.id === id);
        if (!found) {
          renderPresetSelect();
          return;
        }
        compareOriginal = false;
        eq.enabled = true;
        eq.master_gain_db = found.eq.master_gain_db;
        for (let i = 0; i < 4; i++) {
          eq.bands[i] = { ...found.eq.bands[i] };
        }
        renderPresetSelect();
        updateVisuals();
        pushCommit();
      });

      presetSaveBtn.addEventListener("click", () => {
        const curName = userPresets.find((p) => p.id === selectedPresetId)?.name || "My EQ Preset";
        openPromptModal(
          "Save Global EQ Preset",
          { label: "Preset name", defaultValue: curName, placeholder: "e.g. Live FRFR, Studio Bright", confirmText: "Save" },
          async (name) => {
            const saved = await apiPost<GlobalEqPreset>("/api/io/global-eq/presets/save", {
              name,
              eq: JSON.parse(JSON.stringify(eq)),
            });
            const existingIdx = userPresets.findIndex((p) => p.id === saved.id);
            if (existingIdx >= 0) userPresets[existingIdx] = saved;
            else userPresets.push(saved);
            state.config.global_eq_presets = JSON.parse(JSON.stringify(userPresets));
            selectedPresetId = saved.id;
            renderPresetSelect();
            showToast(`Saved Global EQ preset "${saved.name}"`, true);
          },
        );
      });

      presetDelBtn.addEventListener("click", () => {
        const target = userPresets.find((p) => p.id === selectedPresetId);
        if (!target) return;
        apiPost("/api/io/global-eq/presets/delete", { id: target.id })
          .then(() => {
            userPresets = userPresets.filter((p) => p.id !== target.id);
            state.config.global_eq_presets = JSON.parse(JSON.stringify(userPresets));
            selectedPresetId = "";
            renderPresetSelect();
            showToast(`Deleted preset "${target.name}"`, true);
          })
          .catch(() => {});
      });

      let selectedBand = 1; // default focus Band 2 (mid)
      let draggingBand: number | null = null;
      let hoveredBand: number | null = null;
      let draggingQ = false;

      const setTextIfNotEditing = (el: HTMLElement, text: string) => {
        if (el.dataset.editing === "1") return;
        el.textContent = text;
      };

      const showCallout = (anchorX: number, anchorY: number, text: string, strokeColor: string) => {
        calloutTxt.textContent = text;
        const textW = Math.max(105, text.length * 6.3 + 16);
        const boxH = 22;
        let bx = anchorX + 14;
        if (bx + textW > padL + plotW - 4) bx = anchorX - textW - 14;
        bx = Math.max(padL + 4, bx);
        let by = anchorY - boxH - 10;
        if (by < padT + 4) by = anchorY + 14;
        by = Math.min(padT + plotH - boxH - 4, by);
        calloutBg.setAttribute("x", bx.toFixed(1));
        calloutBg.setAttribute("y", by.toFixed(1));
        calloutBg.setAttribute("width", textW.toFixed(1));
        calloutBg.setAttribute("height", String(boxH));
        calloutBg.setAttribute("stroke", strokeColor);
        calloutTxt.setAttribute("x", (bx + 8).toFixed(1));
        calloutTxt.setAttribute("y", (by + 14.8).toFixed(1));
        calloutG.style.display = "";
      };

      const wireEqInlineVal = (
        el: HTMLElement,
        getEditText: () => string,
        applyRaw: (raw: string) => boolean,
        canEdit: () => boolean = () => true,
      ) => {
        el.classList.add("eq-val-editable");
        el.title = "Click to type a value";
        el.addEventListener("click", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          if (el.dataset.editing === "1" || !canEdit()) return;
          el.dataset.editing = "1";
          const inp = document.createElement("input");
          inp.type = "text";
          inp.className = "eq-inline-input";
          inp.value = getEditText();
          el.textContent = "";
          el.appendChild(inp);
          inp.focus();
          inp.select();

          let done = false;
          const finish = (commit: boolean) => {
            if (done) return;
            done = true;
            const raw = inp.value;
            delete el.dataset.editing;
            if (commit && applyRaw(raw)) {
              compareOriginal = false;
              updateVisuals();
              pushCommit();
            } else {
              updateVisuals();
            }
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
          inp.addEventListener("click", (ce) => ce.stopPropagation());
          inp.addEventListener("blur", () => finish(true));
        });
      };

      const updateVisuals = () => {
        // Top bar
        toggleBtn.className = `btn ${eq.enabled ? "primary" : ""}`;
        toggleBtn.textContent = eq.enabled ? "Global EQ: ON" : "Global EQ: OFF";
        compareBtn.className = `btn ${compareOriginal ? "warn-pill" : ""}`;
        compareBtn.textContent = compareOriginal ? "A/B: Orig" : "A/B";
        masterInp.value = String(eq.master_gain_db);
        setTextIfNotEditing(masterVal, fmtDb(eq.master_gain_db));

        // Compute biquad coefficients for each enabled band
        const coeffs = eq.bands.map((b) =>
          b.enabled ? computeBiquadCoeffs(b.mode, sr, b.freq_hz, b.q, b.gain_db) : null,
        );

        const bandPaths: string[][] = eq.bands.map(() => []);
        const totalPath: string[] = [];

        for (let p = 0; p < CURVE_N; p++) {
          const f = curveFreqs[p];
          const xStr = curveXs[p].toFixed(1);
          let sumDb = eq.master_gain_db;
          for (let i = 0; i < 4; i++) {
            const c = coeffs[i];
            if (c) {
              const db = biquadMagDb(c, sr, f);
              sumDb += db;
              bandPaths[i].push(`${p === 0 ? "M" : "L"} ${xStr} ${toY(db + eq.master_gain_db).toFixed(1)}`);
            }
          }
          const y = toY(sumDb);
          totalPath.push(`${p === 0 ? "M" : "L"} ${xStr} ${y.toFixed(1)}`);
        }

        const masterZeroY = toY(eq.master_gain_db);
        const totalD = totalPath.join(" ");
        totalCurveEl.setAttribute("d", totalD);
        totalCurveEl.setAttribute("stroke", eq.enabled ? "#3ddc97" : "#7c8594");
        totalFillEl.setAttribute(
          "d",
          `${totalD} L ${curveXs[CURVE_N - 1].toFixed(1)} ${zeroY.toFixed(1)} L ${curveXs[0].toFixed(1)} ${zeroY.toFixed(1)} Z`,
        );
        totalFillEl.setAttribute("fill", eq.enabled ? "url(#eqFillOn)" : "url(#eqFillOff)");
        bypassBadgeEl.style.display = eq.enabled ? "none" : "";

        for (let i = 0; i < 4; i++) {
          const b = eq.bands[i];
          const cut = isCutMode(b.mode);
          const isSelected = selectedBand === i;
          const isActive = draggingBand === i || isSelected;

          // Individual band response ghost curve + soft fill for selected band
          if (b.enabled) {
            const bd = bandPaths[i].join(" ");
            bandCurveEls[i].setAttribute("d", bd);
            bandCurveEls[i].style.display = "";
            bandCurveEls[i].setAttribute("stroke-opacity", isActive ? "0.92" : eq.enabled ? "0.38" : "0.2");
            bandCurveEls[i].setAttribute("stroke-width", isActive ? "2" : "1.2");
            if (isSelected) {
              bandFillEls[i].setAttribute(
                "d",
                `${bd} L ${curveXs[CURVE_N - 1].toFixed(1)} ${masterZeroY.toFixed(1)} L ${curveXs[0].toFixed(1)} ${masterZeroY.toFixed(1)} Z`,
              );
              bandFillEls[i].style.display = "";
            } else {
              bandFillEls[i].style.display = "none";
            }
          } else {
            bandCurveEls[i].style.display = "none";
            bandFillEls[i].style.display = "none";
          }

          // Graph node position
          const nx = toX(b.freq_hz);
          const nodeDb = (cut ? 0 : b.gain_db) + eq.master_gain_db;
          const ny = toY(nodeDb);
          nodeEls[i].setAttribute("transform", `translate(${nx.toFixed(1)}, ${ny.toFixed(1)})`);
          nodeEls[i].style.opacity = b.enabled ? (eq.enabled ? "1" : "0.62") : "0.32";
          nodeEls[i].classList.toggle("active", isActive);

          // Card controls in place
          const card = cardEls[i];
          card.classList.toggle("bypassed", !b.enabled);
          card.classList.toggle("active-drag", isActive);

          const bToggle = card.querySelector<HTMLButtonElement>("[data-band-toggle]")!;
          bToggle.textContent = b.enabled ? "ON" : "OFF";
          bToggle.className = `btn eq-band-toggle ${b.enabled ? "on" : ""}`;

          const modeSel = card.querySelector<HTMLSelectElement>('[data-f="mode"]')!;
          if (modeSel.value !== b.mode) modeSel.value = b.mode;

          const freqInp = card.querySelector<HTMLInputElement>('[data-f="freq_hz"]')!;
          const freqSliderVal = String(freqToSlider(b.freq_hz));
          if (document.activeElement !== freqInp) freqInp.value = freqSliderVal;
          setTextIfNotEditing(card.querySelector<HTMLElement>('[data-val="freq_hz"]')!, fmtFreq(b.freq_hz));

          const gainRow = card.querySelector<HTMLElement>("[data-gain-row]")!;
          const gainInp = card.querySelector<HTMLInputElement>('[data-f="gain_db"]')!;
          gainInp.disabled = cut;
          gainRow.classList.toggle("disabled", cut);
          if (document.activeElement !== gainInp) gainInp.value = String(b.gain_db);
          setTextIfNotEditing(card.querySelector<HTMLElement>('[data-val="gain_db"]')!, cut ? "—" : fmtDb(b.gain_db));

          const qInp = card.querySelector<HTMLInputElement>('[data-f="q"]')!;
          if (document.activeElement !== qInp) qInp.value = String(b.q);
          setTextIfNotEditing(card.querySelector<HTMLElement>('[data-val="q"]')!, b.q.toFixed(2));
        }

        // Update Selected-Band vertical stem, interactive Q bandwidth handles, and quick-edit bar
        const sb = eq.bands[selectedBand];
        const sbColor = BAND_COLORS[selectedBand];
        const sbX = toX(sb.freq_hz);
        const sbCut = isCutMode(sb.mode);
        const sbGainDb = sbCut ? 0 : sb.gain_db;
        const sbY = toY(sbGainDb + eq.master_gain_db);
        selStemEl.setAttribute("x1", sbX.toFixed(1));
        selStemEl.setAttribute("x2", sbX.toFixed(1));
        selStemEl.setAttribute("stroke", sbColor);
        selStemEl.style.display = sb.enabled ? "" : "none";

        const [qLoF, qHiF] = bandwidthFreqs(sb.freq_hz, sb.q);
        const qLoX = Math.max(padL + 6, Math.min(sbX - 13, toX(qLoF)));
        const qHiX = Math.min(padL + plotW - 6, Math.max(sbX + 13, toX(qHiF)));
        const qY = toY(sbGainDb * 0.5 + eq.master_gain_db);
        qLeftEl.setAttribute("transform", `translate(${qLoX.toFixed(1)}, ${qY.toFixed(1)})`);
        qRightEl.setAttribute("transform", `translate(${qHiX.toFixed(1)}, ${qY.toFixed(1)})`);
        qLeftEl.querySelector("rect")!.setAttribute("stroke", sbColor);
        qRightEl.querySelector("rect")!.setAttribute("stroke", sbColor);
        qSpanEl.setAttribute("x1", qLoX.toFixed(1));
        qSpanEl.setAttribute("x2", qHiX.toFixed(1));
        qSpanEl.setAttribute("y1", qY.toFixed(1));
        qSpanEl.setAttribute("y2", qY.toFixed(1));
        qSpanEl.setAttribute("stroke", sbColor);
        const showHandles = sb.enabled;
        qLeftEl.style.display = showHandles ? "" : "none";
        qRightEl.style.display = showHandles ? "" : "none";
        qSpanEl.style.display = showHandles ? "" : "none";

        // Selected band quick-edit bar sync
        bandPills.forEach((pill, i) => {
          pill.classList.toggle("active", i === selectedBand);
          pill.style.opacity = eq.bands[i].enabled ? "1" : "0.45";
        });
        modePills.forEach((pill) => {
          pill.classList.toggle("active-pill", pill.dataset.quickMode === sb.mode);
        });
        quickBypassBtn.textContent = sb.enabled ? `Band ${selectedBand + 1}: ON` : `Band ${selectedBand + 1}: OFF`;
        quickBypassBtn.className = `btn ${sb.enabled ? "primary" : ""}`;

        // Callout pill for actively dragged / hovered band
        const callIdx = draggingBand !== null ? draggingBand : draggingQ ? selectedBand : hoveredBand;
        if (callIdx !== null) {
          const cb = eq.bands[callIdx];
          const cx = toX(cb.freq_hz);
          const cy = toY((isCutMode(cb.mode) ? 0 : cb.gain_db) + eq.master_gain_db);
          const note = freqToNoteName(cb.freq_hz);
          const modeLbl = MODE_LABEL[cb.mode] || "Peak";
          const gainTxt = isCutMode(cb.mode) ? "" : ` · ${fmtDb(cb.gain_db)}`;
          showCallout(
            cx,
            cy,
            `B${callIdx + 1} ${modeLbl} · ${fmtFreq(cb.freq_hz)}${note ? ` (${note})` : ""}${gainTxt} · Q ${cb.q.toFixed(2)}`,
            BAND_COLORS[callIdx],
          );
        } else {
          calloutG.style.display = "none";
        }
      };

      // Quick-edit bar bindings
      bandPills.forEach((pill, i) => {
        pill.addEventListener("click", () => {
          selectedBand = i;
          updateVisuals();
        });
      });
      modePills.forEach((pill) => {
        pill.addEventListener("click", () => {
          compareOriginal = false;
          eq.bands[selectedBand].mode = pill.dataset.quickMode!;
          if (!eq.bands[selectedBand].enabled) eq.bands[selectedBand].enabled = true;
          updateVisuals();
          pushCommit();
        });
      });
      quickBypassBtn.addEventListener("click", () => {
        compareOriginal = false;
        eq.bands[selectedBand].enabled = !eq.bands[selectedBand].enabled;
        updateVisuals();
        pushCommit();
      });
      quickResetBandBtn.addEventListener("click", () => {
        compareOriginal = false;
        eq.bands[selectedBand].gain_db = 0;
        eq.bands[selectedBand].q = eq.bands[selectedBand].mode === "peak" ? 1.0 : 0.7;
        updateVisuals();
        pushCommit();
      });

      // Top bar bindings
      toggleBtn.addEventListener("click", () => {
        compareOriginal = false;
        eq.enabled = !eq.enabled;
        updateVisuals();
        pushCommit();
      });

      masterInp.addEventListener("input", () => {
        compareOriginal = false;
        eq.master_gain_db = Math.round(parseFloat(masterInp.value) * 10) / 10;
        updateVisuals();
        pushLive();
      });
      masterInp.addEventListener("change", () => {
        compareOriginal = false;
        eq.master_gain_db = Math.round(parseFloat(masterInp.value) * 10) / 10;
        updateVisuals();
        pushCommit();
      });
      masterInp.addEventListener("dblclick", () => {
        compareOriginal = false;
        eq.master_gain_db = 0;
        updateVisuals();
        pushCommit();
      });
      wireEqInlineVal(
        masterVal,
        () => eq.master_gain_db.toFixed(1),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          eq.master_gain_db = Math.round(Math.max(-12, Math.min(12, n)) * 10) / 10;
          return true;
        },
      );

      body.querySelector("#eqReset")?.addEventListener("click", () => {
        compareOriginal = false;
        eq.master_gain_db = 0;
        const defaults: [string, number, number][] = [
          ["low_shelf", 100, 0.7],
          ["peak", 400, 1.0],
          ["peak", 1600, 1.0],
          ["high_shelf", 5500, 0.7],
        ];
        eq.bands.forEach((b, i) => {
          b.enabled = true;
          b.gain_db = 0;
          b.mode = defaults[i][0];
          b.freq_hz = defaults[i][1];
          b.q = defaults[i][2];
        });
        updateVisuals();
        pushCommit();
      });

      // Band card bindings (live `input` + persistent `change`)
      cardEls.forEach((card, idx) => {
        card.addEventListener("pointerdown", () => {
          if (selectedBand !== idx) {
            selectedBand = idx;
            updateVisuals();
          }
        });

        card.querySelector<HTMLButtonElement>("[data-band-toggle]")?.addEventListener("click", () => {
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].enabled = !eq.bands[idx].enabled;
          updateVisuals();
          pushCommit();
        });

        const modeSel = card.querySelector<HTMLSelectElement>('[data-f="mode"]')!;
        modeSel.addEventListener("change", () => {
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].mode = modeSel.value;
          updateVisuals();
          pushCommit();
        });

        const freqInp = card.querySelector<HTMLInputElement>('[data-f="freq_hz"]')!;
        freqInp.addEventListener("input", () => {
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].freq_hz = sliderToFreq(parseFloat(freqInp.value));
          updateVisuals();
          pushLive();
        });
        freqInp.addEventListener("change", () => {
          compareOriginal = false;
          eq.bands[idx].freq_hz = sliderToFreq(parseFloat(freqInp.value));
          updateVisuals();
          pushCommit();
        });

        const gainInp = card.querySelector<HTMLInputElement>('[data-f="gain_db"]')!;
        gainInp.addEventListener("input", () => {
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].gain_db = Math.round(parseFloat(gainInp.value) * 10) / 10;
          updateVisuals();
          pushLive();
        });
        gainInp.addEventListener("change", () => {
          compareOriginal = false;
          eq.bands[idx].gain_db = Math.round(parseFloat(gainInp.value) * 10) / 10;
          updateVisuals();
          pushCommit();
        });
        gainInp.addEventListener("dblclick", () => {
          if (isCutMode(eq.bands[idx].mode)) return;
          compareOriginal = false;
          eq.bands[idx].gain_db = 0;
          updateVisuals();
          pushCommit();
        });

        const qInp = card.querySelector<HTMLInputElement>('[data-f="q"]')!;
        qInp.addEventListener("input", () => {
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].q = Math.round(parseFloat(qInp.value) * 20) / 20;
          updateVisuals();
          pushLive();
        });
        qInp.addEventListener("change", () => {
          compareOriginal = false;
          eq.bands[idx].q = Math.round(parseFloat(qInp.value) * 20) / 20;
          updateVisuals();
          pushCommit();
        });
        qInp.addEventListener("dblclick", () => {
          compareOriginal = false;
          eq.bands[idx].q = eq.bands[idx].mode === "peak" ? 1.0 : 0.7;
          updateVisuals();
          pushCommit();
        });

        // Clickable inline value editing on Freq, Gain, and Q readouts
        wireEqInlineVal(
          card.querySelector<HTMLElement>('[data-val="freq_hz"]')!,
          () => String(Math.round(eq.bands[idx].freq_hz)),
          (raw) => {
            const n = parseNumberToken(raw, true);
            if (n === null) return false;
            eq.bands[idx].freq_hz = Math.round(Math.max(FREQ_SLIDER_MIN, Math.min(FREQ_SLIDER_MAX, n)));
            return true;
          },
        );
        wireEqInlineVal(
          card.querySelector<HTMLElement>('[data-val="gain_db"]')!,
          () => eq.bands[idx].gain_db.toFixed(1),
          (raw) => {
            const n = parseNumberToken(raw, false);
            if (n === null) return false;
            eq.bands[idx].gain_db = Math.round(Math.max(-15, Math.min(15, n)) * 10) / 10;
            return true;
          },
          () => !isCutMode(eq.bands[idx].mode),
        );
        wireEqInlineVal(
          card.querySelector<HTMLElement>('[data-val="q"]')!,
          () => eq.bands[idx].q.toFixed(2),
          (raw) => {
            const n = parseNumberToken(raw, false);
            if (n === null) return false;
            eq.bands[idx].q = Math.round(Math.max(0.3, Math.min(6.0, n)) * 100) / 100;
            return true;
          },
        );
      });

      // Interactive SVG node drag + Q handles + hover crosshair + right-click shape cycle + dblclick place
      const clientToSvg = (ev: PointerEvent | MouseEvent) => {
        const ctm = svg.getScreenCTM();
        if (ctm) {
          const pt = svg.createSVGPoint();
          pt.x = ev.clientX;
          pt.y = ev.clientY;
          const mapped = pt.matrixTransform(ctm.inverse());
          return { x: mapped.x, y: mapped.y };
        }
        const rect = svg.getBoundingClientRect();
        return {
          x: ((ev.clientX - rect.left) / Math.max(1, rect.width)) * W,
          y: ((ev.clientY - rect.top) / Math.max(1, rect.height)) * H,
        };
      };

      svg.addEventListener("pointermove", (ev) => {
        const pt = clientToSvg(ev);
        if (pt.x < padL || pt.x > padL + plotW || pt.y < padT || pt.y > padT + plotH) {
          crossX.style.display = "none";
          crossY.style.display = "none";
          if (draggingBand === null && !draggingQ) cursorHud.textContent = defaultHint;
          return;
        }
        crossX.setAttribute("x1", pt.x.toFixed(1));
        crossX.setAttribute("x2", pt.x.toFixed(1));
        crossX.style.display = "";
        crossY.setAttribute("y1", pt.y.toFixed(1));
        crossY.setAttribute("y2", pt.y.toFixed(1));
        crossY.style.display = "";
        const f = fromX(pt.x);
        const db = fromY(pt.y);
        const note = freqToNoteName(f);
        cursorHud.textContent = `${fmtFreq(f)}${note ? ` · ${note}` : ""} · ${fmtDb(db)}`;
      });
      svg.addEventListener("pointerleave", () => {
        crossX.style.display = "none";
        crossY.style.display = "none";
        if (draggingBand === null && !draggingQ) cursorHud.textContent = defaultHint;
      });

      // Double-click empty plot area to move selected band directly to that frequency & gain
      svg.addEventListener("dblclick", (ev) => {
        const target = ev.target as Element | null;
        if (target?.closest("[data-eq-node]") || target?.closest("[data-eq-q-side]")) return;
        const pt = clientToSvg(ev);
        if (pt.x < padL || pt.x > padL + plotW || pt.y < padT || pt.y > padT + plotH) return;
        compareOriginal = false;
        const b = eq.bands[selectedBand];
        b.enabled = true;
        b.freq_hz = snapFreq(fromX(pt.x));
        if (!isCutMode(b.mode)) {
          b.gain_db = Math.round(Math.max(-15, Math.min(15, fromY(pt.y) - eq.master_gain_db)) * 10) / 10;
        }
        updateVisuals();
        pushCommit();
      });

      // Interactive Q diamond side-handles for selected band
      for (const [handleEl, side] of [[qLeftEl, "left"], [qRightEl, "right"]] as const) {
        handleEl.addEventListener("pointerenter", () => { hoveredBand = selectedBand; updateVisuals(); });
        handleEl.addEventListener("pointerleave", () => { if (hoveredBand === selectedBand) { hoveredBand = null; updateVisuals(); } });
        handleEl.addEventListener("pointerdown", (downEv) => {
          if (downEv.button !== 0) return;
          downEv.preventDefault();
          downEv.stopPropagation();
          compareOriginal = false;
          draggingQ = true;
          updateVisuals();
          const onMove = (ev: PointerEvent) => {
            const pt = clientToSvg(ev);
            eq.bands[selectedBand].q = qFromBandwidthHandle(eq.bands[selectedBand].freq_hz, fromX(pt.x), side, 0.3, 6.0);
            updateVisuals();
            pushLive();
          };
          const onUp = () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onUp);
            draggingQ = false;
            updateVisuals();
            pushCommit();
          };
          window.addEventListener("pointermove", onMove);
          window.addEventListener("pointerup", onUp);
          window.addEventListener("pointercancel", onUp);
        });
      }

      nodeEls.forEach((nodeEl, idx) => {
        nodeEl.addEventListener("pointerenter", () => { hoveredBand = idx; updateVisuals(); });
        nodeEl.addEventListener("pointerleave", () => { if (hoveredBand === idx) { hoveredBand = null; updateVisuals(); } });

        nodeEl.addEventListener("contextmenu", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          compareOriginal = false;
          selectedBand = idx;
          if (ev.shiftKey) {
            eq.bands[idx].enabled = !eq.bands[idx].enabled;
          } else {
            const cur = MODE_OPTIONS.findIndex(([v]) => v === eq.bands[idx].mode);
            eq.bands[idx].mode = MODE_OPTIONS[(cur + 1) % MODE_OPTIONS.length][0];
            eq.bands[idx].enabled = true;
          }
          updateVisuals();
          pushCommit();
        });

        nodeEl.addEventListener("dblclick", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          compareOriginal = false;
          selectedBand = idx;
          eq.bands[idx].gain_db = 0;
          eq.bands[idx].q = eq.bands[idx].mode === "peak" ? 1.0 : 0.7;
          updateVisuals();
          pushCommit();
        });

        nodeEl.addEventListener(
          "wheel",
          (ev) => {
            ev.preventDefault();
            compareOriginal = false;
            selectedBand = idx;
            const delta = ev.deltaY < 0 ? 0.15 : -0.15;
            eq.bands[idx].q = Math.round(Math.max(0.3, Math.min(6.0, eq.bands[idx].q + delta)) * 20) / 20;
            updateVisuals();
            pushLive();
            scheduleWheelCommit();
          },
          { passive: false },
        );

        nodeEl.addEventListener("pointerdown", (downEv) => {
          if (downEv.button !== 0) return;
          downEv.preventDefault();
          downEv.stopPropagation();
          compareOriginal = false;
          selectedBand = idx;
          draggingBand = idx;
          if (!eq.bands[idx].enabled) {
            eq.bands[idx].enabled = true;
          }
          nodeEl.style.cursor = "grabbing";
          const startY = downEv.clientY;
          const startQ = eq.bands[idx].q;
          const startFreq = eq.bands[idx].freq_hz;
          const startGain = eq.bands[idx].gain_db;
          const startPt = clientToSvg(downEv);
          updateVisuals();

          const onMove = (ev: PointerEvent) => {
            const pt = clientToSvg(ev);
            if (ev.shiftKey) {
              const dq = (startY - ev.clientY) * 0.025;
              eq.bands[idx].q = Math.round(Math.max(0.3, Math.min(6.0, startQ + dq)) * 20) / 20;
            } else if (ev.altKey) {
              // Ultra-fine precision drag with Alt/Option
              const dx = (pt.x - startPt.x) * 0.22;
              const dy = (pt.y - startPt.y) * 0.22;
              const fineX = toX(startFreq) + dx;
              eq.bands[idx].freq_hz = snapFreq(fromX(fineX));
              if (!isCutMode(eq.bands[idx].mode)) {
                const fineGain = startGain - (dy / plotH) * (2 * dbRange);
                eq.bands[idx].gain_db = Math.round(Math.max(-15, Math.min(15, fineGain)) * 10) / 10;
              }
            } else {
              eq.bands[idx].freq_hz = snapFreq(fromX(pt.x));
              if (!isCutMode(eq.bands[idx].mode)) {
                const rawGain = fromY(pt.y) - eq.master_gain_db;
                eq.bands[idx].gain_db = Math.round(Math.max(-15, Math.min(15, rawGain)) * 10) / 10;
              }
            }
            updateVisuals();
            pushLive();
          };

          const onUp = () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onUp);
            nodeEl.style.cursor = "grab";
            draggingBand = null;
            updateVisuals();
            pushCommit();
          };

          window.addEventListener("pointermove", onMove);
          window.addEventListener("pointerup", onUp);
          window.addEventListener("pointercancel", onUp);
        });
      });

      // Keyboard fine-nudging for the selected band (disabled while typing in inputs/selects)
      keyHandler = (ke: KeyboardEvent) => {
        const tag = (ke.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        const b = eq.bands[selectedBand];
        let changed = false;
        if (ke.key === "ArrowLeft" || ke.key === "ArrowRight") {
          const factor = ke.shiftKey ? 1.08 : 1.02;
          b.freq_hz = snapFreq(ke.key === "ArrowRight" ? b.freq_hz * factor : b.freq_hz / factor);
          changed = true;
        } else if ((ke.key === "ArrowUp" || ke.key === "ArrowDown") && !isCutMode(b.mode)) {
          const step = ke.shiftKey ? 1.0 : 0.2;
          b.gain_db = Math.round(Math.max(-15, Math.min(15, b.gain_db + (ke.key === "ArrowUp" ? step : -step))) * 10) / 10;
          changed = true;
        } else if (ke.key === "[" || ke.key === "]") {
          const step = ke.shiftKey ? 0.3 : 0.1;
          b.q = Math.round(Math.max(0.3, Math.min(6.0, b.q + (ke.key === "]" ? step : -step))) * 20) / 20;
          changed = true;
        } else if (ke.key === "b" || ke.key === "B") {
          b.enabled = !b.enabled;
          changed = true;
        } else if (ke.key === "0" && !isCutMode(b.mode)) {
          b.gain_db = 0;
          changed = true;
        } else if (ke.key >= "1" && ke.key <= "4") {
          selectedBand = parseInt(ke.key, 10) - 1;
          updateVisuals();
          ke.preventDefault();
          return;
        }
        if (changed) {
          ke.preventDefault();
          compareOriginal = false;
          updateVisuals();
          pushLive();
          scheduleWheelCommit();
        }
      };
      window.addEventListener("keydown", keyHandler);

      updateVisuals();
    },
    true,
    "rigfoundry.modalSize.globalEq",
    () => {
      if (keyHandler) {
        window.removeEventListener("keydown", keyHandler);
        keyHandler = null;
      }
      activeSpectrumSink = null;
      setEqOpenHighlight(false);
      apiPost("/api/audio/spectrum", { active: false }).catch(() => {});
      if (dirtyUncommitted || wheelCommitTimer !== null) {
        pushCommit();
      }
    },
  );
}

// ---- 3b. Per-Slot EQ & Mix Modal Dialog ----
export function openSlotEqModal(state: FullStateDto, slot: number, block: SlotBlock) {
  const strip: SlotStrip = {
    mix: block.strip.mix ?? 1.0,
    input_gain_db: block.strip.input_gain_db ?? 0.0,
    level_db: block.strip.level_db ?? 0.0,
    phase_l: !!block.strip.phase_l,
    phase_r: !!block.strip.phase_r,
    eq_enabled: !!block.strip.eq_enabled,
    low_cut_hz: block.strip.low_cut_hz ?? 20.0,
    high_cut_hz: block.strip.high_cut_hz ?? 20000.0,
    mid_freq_hz: block.strip.mid_freq_hz ?? 800.0,
    mid_gain_db: block.strip.mid_gain_db ?? 0.0,
    mid_q: block.strip.mid_q ?? 0.7,
  };
  const sr = state.config.sample_rate || 48000;
  const dispName = slotDisplayName(block);

  // Ordered, coalesced live + commit API pusher (never triggers DOM teardown while dragging)
  let inFlight = false;
  let pendingLive = false;
  let pendingCommit = false;
  let dirtyUncommitted = false;
  let wheelCommitTimer: number | null = null;
  let keyHandler: ((ke: KeyboardEvent) => void) | null = null;

  const syncLocalBlock = () => {
    block.strip = { ...strip };
    if (state.rig.slots[slot]) {
      state.rig.slots[slot]!.strip = { ...strip };
    }
  };

  const flushPush = () => {
    if (inFlight) return;
    if (!pendingLive && !pendingCommit) return;
    const commit = pendingCommit;
    pendingLive = false;
    pendingCommit = false;
    inFlight = true;
    if (commit) dirtyUncommitted = false;
    const payload: SlotStrip = { ...strip };
    apiPost(commit ? "/api/chain/slot/strip" : "/api/chain/slot/strip?live=1", { slot, strip: payload })
      .catch(() => {})
      .finally(() => {
        inFlight = false;
        if (pendingLive || pendingCommit) flushPush();
      });
  };

  const pushLive = () => {
    dirtyUncommitted = true;
    syncLocalBlock();
    pendingLive = true;
    flushPush();
  };

  const pushCommit = () => {
    if (wheelCommitTimer !== null) {
      window.clearTimeout(wheelCommitTimer);
      wheelCommitTimer = null;
    }
    syncLocalBlock();
    pendingCommit = true;
    flushPush();
  };

  const scheduleWheelCommit = () => {
    if (wheelCommitTimer !== null) window.clearTimeout(wheelCommitTimer);
    wheelCommitTimer = window.setTimeout(() => {
      wheelCommitTimer = null;
      pushCommit();
    }, 250);
  };

  const W = 680;
  const H = 264;
  const padL = 38;
  const padR = 14;
  const padT = 16;
  const padB = 26;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const fMin = Math.log(20);
  const fMax = Math.log(20000);
  const SCALES = [12, 18, 24] as const;
  let scaleIdx = 2; // default 24 dB (±24 dB, showing +18..0..-18 cleanly)
  const dbRange = () => SCALES[scaleIdx];

  const toX = (f: number) => padL + ((Math.log(Math.max(20, Math.min(20000, f))) - fMin) / (fMax - fMin)) * plotW;
  const fromX = (x: number) => Math.exp(fMin + Math.max(0, Math.min(1, (x - padL) / plotW)) * (fMax - fMin));
  const toY = (db: number) => {
    const r = dbRange();
    return padT + ((r - Math.max(-r, Math.min(r, db))) / (2 * r)) * plotH;
  };
  const fromY = (y: number) => {
    const r = dbRange();
    return r - Math.max(0, Math.min(1, (y - padT) / plotH)) * (2 * r);
  };

  const CURVE_N = 220;
  const curveFreqs: number[] = [];
  const curveXs: number[] = [];
  for (let i = 0; i < CURVE_N; i++) {
    const t = i / (CURVE_N - 1);
    curveFreqs.push(Math.exp(fMin + t * (fMax - fMin)));
    curveXs.push(padL + t * plotW);
  }

  const majorFreqs: [number, string][] = [
    [20, "20 Hz"],
    [50, "50"],
    [100, "100"],
    [200, "200"],
    [500, "500"],
    [1000, "1k"],
    [2000, "2k"],
    [5000, "5k"],
    [10000, "10k"],
  ];
  const minorFreqs = [30, 40, 60, 80, 150, 300, 400, 700, 1500, 3000, 4000, 7000, 15000];

  type BandId = "lc" | "mid" | "hc";
  let selectedBand: BandId = "mid";
  let draggingNode: BandId | "q" | null = null;
  let hoveredNode: BandId | "q" | null = null;

  openModalShell(
    `${dispName} — Slot EQ & Mix`,
    (body) => {
      body.innerHTML = `
        <div class="seq-modal">
          <div class="seq-io-row">
            <div class="seq-slider-ctrl" title="Pre-block Input Gain (double-click slider to reset to 0.0 dB)">
              <span class="seq-lbl">Input Gain</span>
              <input type="range" class="seq-range" id="seqInGain" min="-18" max="18" step="0.1" value="${strip.input_gain_db ?? 0}" />
              <strong class="seq-val" id="seqInGainVal"></strong>
            </div>
            <div class="seq-slider-ctrl" title="Post-block Output Gain (double-click slider to reset to 0.0 dB)">
              <span class="seq-lbl">Output Gain</span>
              <input type="range" class="seq-range" id="seqOutGain" min="-24" max="12" step="0.1" value="${strip.level_db}" />
              <strong class="seq-val" id="seqOutGainVal"></strong>
            </div>
          </div>

          <div class="seq-main">
            <div class="seq-graph-col">
              <svg class="seq-svg" id="seqSvg" viewBox="0 0 ${W} ${H}">
                <defs>
                  <clipPath id="seqPlotClip">
                    <rect x="${padL}" y="${padT}" width="${plotW}" height="${plotH}" />
                  </clipPath>
                  <linearGradient id="seqFillOn" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="#3ddc97" stop-opacity="0.24" />
                    <stop offset="100%" stop-color="#3ddc97" stop-opacity="0.02" />
                  </linearGradient>
                  <linearGradient id="seqFillOff" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="#9aa3b2" stop-opacity="0.12" />
                    <stop offset="100%" stop-color="#9aa3b2" stop-opacity="0.01" />
                  </linearGradient>
                </defs>
                <rect x="${padL}" y="${padT}" width="${plotW}" height="${plotH}" fill="#0c0e13" stroke="#262b36" stroke-width="1" rx="3" />
                ${minorFreqs
                  .map(
                    (f) =>
                      `<line x1="${toX(f).toFixed(1)}" y1="${padT}" x2="${toX(f).toFixed(1)}" y2="${padT + plotH}" stroke="#151922" stroke-width="0.75" />`,
                  )
                  .join("")}
                ${majorFreqs
                  .map(
                    ([f, lbl]) => `
                    <line x1="${toX(f).toFixed(1)}" y1="${padT}" x2="${toX(f).toFixed(1)}" y2="${padT + plotH}" stroke="#202531" stroke-width="1" />
                    <text x="${toX(f).toFixed(1)}" y="${H - 8}" fill="#7c8697" font-size="9.5" text-anchor="middle">${lbl}</text>`,
                  )
                  .join("")}
                <g data-seq-db-grid></g>
                <g clip-path="url(#seqPlotClip)">
                  <path data-lc-curve fill="none" stroke="#38bdf8" stroke-width="1.2" stroke-opacity="0.48" />
                  <path data-hc-curve fill="none" stroke="#ec4899" stroke-width="1.2" stroke-opacity="0.48" />
                  <path data-mid-fill fill="#f59e0b" fill-opacity="0.11" />
                  <path data-mid-curve fill="none" stroke="#f59e0b" stroke-width="1.3" stroke-opacity="0.55" />
                  <path data-total-fill fill="url(#seqFillOn)" />
                  <path data-total-curve fill="none" stroke="#3ddc97" stroke-width="2.4" stroke-linejoin="round" stroke-linecap="round" />
                  <line data-sel-stem y1="${padT}" y2="${padT + plotH}" stroke-width="1" stroke-opacity="0.3" stroke-dasharray="3 3" style="pointer-events:none" />
                  <line data-q-span stroke="#f59e0b" stroke-width="1.25" stroke-opacity="0.6" stroke-dasharray="3 2" style="pointer-events:none" />
                  <line data-cross-x y1="${padT}" y2="${padT + plotH}" stroke="#94a3b8" stroke-width="0.8" stroke-opacity="0.28" stroke-dasharray="2 3" style="display:none;pointer-events:none" />
                  <line data-cross-y x1="${padL}" x2="${padL + plotW}" stroke="#94a3b8" stroke-width="0.8" stroke-opacity="0.28" stroke-dasharray="2 3" style="display:none;pointer-events:none" />
                </g>
                <text data-seq-hud x="${padL + plotW - 6}" y="${padT + 13}" fill="#7f8b9c" font-size="9.5" font-weight="600" text-anchor="end" style="pointer-events:none"></text>
                <g data-q-handles>
                  <g class="eq-q-handle" data-seq-q-side="left" style="cursor:ew-resize">
                    <circle r="10" fill="transparent" />
                    <rect x="-3.8" y="-3.8" width="7.6" height="7.6" transform="rotate(45)" fill="#0f1217" stroke="#f59e0b" stroke-width="1.7" />
                  </g>
                  <g class="eq-q-handle" data-seq-q-side="right" style="cursor:ew-resize">
                    <circle r="10" fill="transparent" />
                    <rect x="-3.8" y="-3.8" width="7.6" height="7.6" transform="rotate(45)" fill="#0f1217" stroke="#f59e0b" stroke-width="1.7" />
                  </g>
                </g>
                <g data-seq-nodes>
                  <g class="eq-node" data-seq-node="lc" style="cursor:ew-resize">
                    <circle class="eq-node-halo" r="14" fill="#38bdf8" fill-opacity="0.16" />
                    <circle class="eq-node-dot" r="8" fill="#12161e" stroke="#38bdf8" stroke-width="2.2" />
                    <text y="3.2" fill="#f3f5f8" font-size="8.5" font-weight="700" text-anchor="middle" style="pointer-events:none">LC</text>
                  </g>
                  <g class="eq-node" data-seq-node="mid" style="cursor:grab">
                    <circle class="eq-node-halo" r="15" fill="#f59e0b" fill-opacity="0.18" />
                    <circle class="eq-node-dot" r="8.5" fill="#12161e" stroke="#f59e0b" stroke-width="2.2" />
                    <text y="3.2" fill="#f3f5f8" font-size="9.5" font-weight="700" text-anchor="middle" style="pointer-events:none">M</text>
                  </g>
                  <g class="eq-node" data-seq-node="hc" style="cursor:ew-resize">
                    <circle class="eq-node-halo" r="14" fill="#ec4899" fill-opacity="0.16" />
                    <circle class="eq-node-dot" r="8" fill="#12161e" stroke="#ec4899" stroke-width="2.2" />
                    <text y="3.2" fill="#f3f5f8" font-size="8.5" font-weight="700" text-anchor="middle" style="pointer-events:none">HC</text>
                  </g>
                </g>
                <g data-seq-callout style="display:none;pointer-events:none">
                  <rect data-callout-bg rx="5" fill="#10141c" fill-opacity="0.95" stroke="#384354" stroke-width="1" />
                  <text data-callout-txt fill="#eef3fa" font-size="10" font-weight="600"></text>
                </g>
              </svg>
            </div>

            <div class="seq-sidebar">
              <div class="seq-side-row">
                <span class="seq-lbl">EQ</span>
                <button type="button" class="seq-switch" id="seqEqSwitch" role="switch" aria-label="Toggle Slot EQ"></button>
              </div>

              <div class="seq-band-tabs" title="Select band to edit">
                <button type="button" class="btn seq-band-tab" data-seq-tab="lc">Low Cut</button>
                <button type="button" class="btn seq-band-tab" data-seq-tab="mid">Mid</button>
                <button type="button" class="btn seq-band-tab" data-seq-tab="hc">High Cut</button>
              </div>

              <div class="seq-field-group">
                <span class="seq-field-lbl">Frequency</span>
                <div class="seq-num-box" id="seqFreqBox" title="Click to type frequency or drag left/right on graph"></div>
              </div>

              <div class="seq-field-group" id="seqGainGroup">
                <span class="seq-field-lbl">Gain</span>
                <div class="seq-num-box" id="seqGainBox" title="Click to type Mid gain in dB"></div>
              </div>

              <div class="seq-field-group" id="seqQGroup">
                <span class="seq-field-lbl">Q</span>
                <div class="seq-num-box" id="seqQBox" title="Click to type Mid Q (0.30 - 6.00)"></div>
              </div>

              <div class="seq-side-spacer"></div>

              <button type="button" class="btn seq-reset-btn" id="seqResetBtn" title="Reset Low Cut, Mid Peak, High Cut, Input/Output Gain, Mix &amp; Phase">Reset</button>
              <button type="button" class="btn seq-scale-btn" id="seqScaleBtn" title="Cycle vertical dB display scale (±12 / ±18 / ±24 dB)"></button>
            </div>
          </div>

          <div class="seq-bottom-row">
            <div class="seq-slider-ctrl seq-mix-ctrl" title="Wet/Dry Block Mix (double-click slider to reset to 100%)">
              <span class="seq-lbl">Block Mix</span>
              <input type="range" class="seq-range" id="seqMix" min="0" max="100" step="1" value="${Math.round(strip.mix * 100)}" />
              <strong class="seq-val" id="seqMixVal"></strong>
            </div>
            <div class="seq-phase-wrap">
              <span class="seq-lbl">Phase Φ</span>
              <button type="button" class="seq-switch" id="seqPhaseSwitch" role="switch" aria-label="Invert stereo phase"></button>
              <div class="seq-phase-lr" title="Independent Left / Right channel polarity invert">
                <button type="button" class="btn seq-lr-btn" id="seqPhaseL">L</button>
                <button type="button" class="btn seq-lr-btn" id="seqPhaseR">R</button>
              </div>
            </div>
          </div>
        </div>
      `;

      const svg = body.querySelector("#seqSvg") as SVGSVGElement;
      const dbGridG = svg.querySelector("[data-seq-db-grid]") as SVGGElement;
      const lcCurveEl = svg.querySelector("[data-lc-curve]") as SVGPathElement;
      const hcCurveEl = svg.querySelector("[data-hc-curve]") as SVGPathElement;
      const midCurveEl = svg.querySelector("[data-mid-curve]") as SVGPathElement;
      const midFillEl = svg.querySelector("[data-mid-fill]") as SVGPathElement;
      const totalCurveEl = svg.querySelector("[data-total-curve]") as SVGPathElement;
      const totalFillEl = svg.querySelector("[data-total-fill]") as SVGPathElement;
      const selStemEl = svg.querySelector("[data-sel-stem]") as SVGLineElement;
      const qSpanEl = svg.querySelector("[data-q-span]") as SVGLineElement;
      const qLeftEl = svg.querySelector('[data-seq-q-side="left"]') as SVGGElement;
      const qRightEl = svg.querySelector('[data-seq-q-side="right"]') as SVGGElement;
      const crossX = svg.querySelector("[data-cross-x]") as SVGLineElement;
      const crossY = svg.querySelector("[data-cross-y]") as SVGLineElement;
      const hudTxt = svg.querySelector("[data-seq-hud]") as SVGTextElement;
      const lcNode = svg.querySelector('[data-seq-node="lc"]') as SVGGElement;
      const midNode = svg.querySelector('[data-seq-node="mid"]') as SVGGElement;
      const hcNode = svg.querySelector('[data-seq-node="hc"]') as SVGGElement;
      const calloutG = svg.querySelector("[data-seq-callout]") as SVGGElement;
      const calloutBg = calloutG.querySelector("[data-callout-bg]") as SVGRectElement;
      const calloutTxt = calloutG.querySelector("[data-callout-txt]") as SVGTextElement;

      const inGainInp = body.querySelector("#seqInGain") as HTMLInputElement;
      const inGainVal = body.querySelector("#seqInGainVal") as HTMLElement;
      const outGainInp = body.querySelector("#seqOutGain") as HTMLInputElement;
      const outGainVal = body.querySelector("#seqOutGainVal") as HTMLElement;
      const mixInp = body.querySelector("#seqMix") as HTMLInputElement;
      const mixVal = body.querySelector("#seqMixVal") as HTMLElement;
      const eqSwitch = body.querySelector("#seqEqSwitch") as HTMLButtonElement;
      const phaseSwitch = body.querySelector("#seqPhaseSwitch") as HTMLButtonElement;
      const phaseLBtn = body.querySelector("#seqPhaseL") as HTMLButtonElement;
      const phaseRBtn = body.querySelector("#seqPhaseR") as HTMLButtonElement;
      const scaleBtn = body.querySelector("#seqScaleBtn") as HTMLButtonElement;
      const resetBtn = body.querySelector("#seqResetBtn") as HTMLButtonElement;
      const tabBtns = Array.from(body.querySelectorAll<HTMLButtonElement>("[data-seq-tab]"));
      const freqBox = body.querySelector("#seqFreqBox") as HTMLElement;
      const gainGroup = body.querySelector("#seqGainGroup") as HTMLElement;
      const gainBox = body.querySelector("#seqGainBox") as HTMLElement;
      const qGroup = body.querySelector("#seqQGroup") as HTMLElement;
      const qBox = body.querySelector("#seqQBox") as HTMLElement;

      const setRangeFill = (inp: HTMLInputElement) => {
        const min = parseFloat(inp.min);
        const max = parseFloat(inp.max);
        const val = parseFloat(inp.value);
        const pct = max > min ? ((val - min) / (max - min)) * 100 : 0;
        inp.style.setProperty("--fill-pct", `${pct.toFixed(1)}%`);
      };

      const renderDbGrid = () => {
        const r = dbRange();
        const step = r <= 12 ? 3 : 6;
        const dbs: number[] = [];
        for (let d = r - step; d >= -(r - step); d -= step) {
          dbs.push(d);
        }
        dbGridG.innerHTML = dbs
          .map(
            (db) => `
            <line x1="${padL}" y1="${toY(db).toFixed(1)}" x2="${padL + plotW}" y2="${toY(db).toFixed(1)}"
              stroke="${db === 0 ? "#3f4959" : "#1b202b"}" stroke-width="${db === 0 ? "1.2" : "0.9"}" />
            <text x="${padL - 6}" y="${(toY(db) + 3.2).toFixed(1)}" fill="${db === 0 ? "#a9b3c4" : "#6f798a"}" font-size="9.5" text-anchor="end">${db === 0 ? "0 dB" : db > 0 ? `+${db}` : db}</text>`,
          )
          .join("");
      };

      const wireInlineBox = (
        el: HTMLElement,
        getEditText: () => string,
        applyRaw: (raw: string) => boolean,
      ) => {
        el.addEventListener("click", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          if (el.dataset.editing === "1") return;
          el.dataset.editing = "1";
          const inp = document.createElement("input");
          inp.type = "text";
          inp.className = "seq-num-input";
          inp.value = getEditText();
          el.textContent = "";
          el.appendChild(inp);
          inp.focus();
          inp.select();

          let done = false;
          const finish = (commit: boolean) => {
            if (done) return;
            done = true;
            const raw = inp.value;
            delete el.dataset.editing;
            if (commit && applyRaw(raw)) {
              updateVisuals();
              pushCommit();
            } else {
              updateVisuals();
            }
          };
          inp.addEventListener("keydown", (ke) => {
            if (ke.key === "Enter") { ke.preventDefault(); finish(true); }
            else if (ke.key === "Escape") { ke.preventDefault(); finish(false); }
          });
          inp.addEventListener("click", (ce) => ce.stopPropagation());
          inp.addEventListener("blur", () => finish(true));
        });
      };

      const setBoxText = (el: HTMLElement, text: string) => {
        if (el.dataset.editing === "1") return;
        el.textContent = text;
      };

      const showCallout = (anchorX: number, anchorY: number, text: string, strokeColor: string) => {
        calloutTxt.textContent = text;
        const textW = Math.max(96, text.length * 6.2 + 16);
        const boxH = 22;
        let bx = anchorX + 14;
        if (bx + textW > padL + plotW - 4) bx = anchorX - textW - 14;
        bx = Math.max(padL + 4, bx);
        let by = anchorY - boxH - 10;
        if (by < padT + 4) by = anchorY + 14;
        by = Math.min(padT + plotH - boxH - 4, by);
        calloutBg.setAttribute("x", bx.toFixed(1));
        calloutBg.setAttribute("y", by.toFixed(1));
        calloutBg.setAttribute("width", textW.toFixed(1));
        calloutBg.setAttribute("height", String(boxH));
        calloutBg.setAttribute("stroke", strokeColor);
        calloutTxt.setAttribute("x", (bx + 8).toFixed(1));
        calloutTxt.setAttribute("y", (by + 14.5).toFixed(1));
        calloutG.style.display = "";
      };

      const updateVisuals = () => {
        const zeroY = toY(0);
        const hpActive = strip.low_cut_hz > 20.5;
        const lpActive = strip.high_cut_hz < 19950;
        const midActive = Math.abs(strip.mid_gain_db) > 0.05;

        const hpC = computeBiquadCoeffs("low_cut", sr, strip.low_cut_hz, 0.707, 0);
        const lpC = computeBiquadCoeffs("high_cut", sr, strip.high_cut_hz, 0.707, 0);
        const midC = computeBiquadCoeffs("peak", sr, strip.mid_freq_hz, strip.mid_q, strip.mid_gain_db);

        const lcPts: string[] = [];
        const hcPts: string[] = [];
        const midPts: string[] = [];
        const totPts: string[] = [];

        for (let i = 0; i < CURVE_N; i++) {
          const f = curveFreqs[i];
          const xs = curveXs[i].toFixed(1);
          const lcDb = hpActive ? biquadMagDb(hpC, sr, f) : 0;
          const hcDb = lpActive ? biquadMagDb(lpC, sr, f) : 0;
          const midDb = midActive ? biquadMagDb(midC, sr, f) : 0;
          const sumDb = lcDb + hcDb + midDb;
          const cmd = i === 0 ? "M" : "L";
          lcPts.push(`${cmd} ${xs} ${toY(lcDb).toFixed(1)}`);
          hcPts.push(`${cmd} ${xs} ${toY(hcDb).toFixed(1)}`);
          midPts.push(`${cmd} ${xs} ${toY(midDb).toFixed(1)}`);
          totPts.push(`${cmd} ${xs} ${toY(sumDb).toFixed(1)}`);
        }

        lcCurveEl.setAttribute("d", hpActive ? lcPts.join(" ") : "");
        hcCurveEl.setAttribute("d", lpActive ? hcPts.join(" ") : "");
        const midD = midActive ? midPts.join(" ") : "";
        midCurveEl.setAttribute("d", midD);
        midFillEl.setAttribute(
          "d",
          midActive
            ? `${midD} L ${curveXs[CURVE_N - 1].toFixed(1)} ${zeroY.toFixed(1)} L ${curveXs[0].toFixed(1)} ${zeroY.toFixed(1)} Z`
            : "",
        );
        lcCurveEl.style.opacity = strip.eq_enabled ? (selectedBand === "lc" ? "0.9" : "0.42") : "0.2";
        hcCurveEl.style.opacity = strip.eq_enabled ? (selectedBand === "hc" ? "0.9" : "0.42") : "0.2";
        midCurveEl.style.opacity = strip.eq_enabled ? (selectedBand === "mid" ? "0.9" : "0.45") : "0.2";
        midFillEl.style.display = strip.eq_enabled && midActive ? "" : "none";

        const totalD = totPts.join(" ");
        totalCurveEl.setAttribute("d", totalD);
        totalCurveEl.setAttribute("stroke", strip.eq_enabled ? "#3ddc97" : "#8b93a2");
        totalFillEl.setAttribute(
          "d",
          `${totalD} L ${curveXs[CURVE_N - 1].toFixed(1)} ${zeroY.toFixed(1)} L ${curveXs[0].toFixed(1)} ${zeroY.toFixed(1)} Z`,
        );
        totalFillEl.setAttribute("fill", strip.eq_enabled ? "url(#seqFillOn)" : "url(#seqFillOff)");

        // Position 3 nodes
        const lcX = toX(strip.low_cut_hz);
        const lcY = toY(hpActive ? -3 : 0);
        lcNode.setAttribute("transform", `translate(${lcX.toFixed(1)}, ${lcY.toFixed(1)})`);
        lcNode.style.opacity = strip.eq_enabled ? "1" : "0.52";
        lcNode.classList.toggle("active", selectedBand === "lc" || draggingNode === "lc");

        const midX = toX(strip.mid_freq_hz);
        const midY = toY(strip.mid_gain_db);
        midNode.setAttribute("transform", `translate(${midX.toFixed(1)}, ${midY.toFixed(1)})`);
        midNode.style.opacity = strip.eq_enabled ? "1" : "0.52";
        midNode.classList.toggle("active", selectedBand === "mid" || draggingNode === "mid" || draggingNode === "q");

        const hcX = toX(strip.high_cut_hz);
        const hcY = toY(lpActive ? -3 : 0);
        hcNode.setAttribute("transform", `translate(${hcX.toFixed(1)}, ${hcY.toFixed(1)})`);
        hcNode.style.opacity = strip.eq_enabled ? "1" : "0.52";
        hcNode.classList.toggle("active", selectedBand === "hc" || draggingNode === "hc");

        // Selected band vertical guide stem
        const selX = selectedBand === "lc" ? lcX : selectedBand === "hc" ? hcX : midX;
        const selClr = selectedBand === "lc" ? "#38bdf8" : selectedBand === "hc" ? "#ec4899" : "#f59e0b";
        selStemEl.setAttribute("x1", selX.toFixed(1));
        selStemEl.setAttribute("x2", selX.toFixed(1));
        selStemEl.setAttribute("stroke", selClr);

        // Mid Q bandwidth handles (shown prominently when Mid is selected)
        const [qLoF, qHiF] = bandwidthFreqs(strip.mid_freq_hz, strip.mid_q);
        const qLoX = Math.max(padL + 6, Math.min(midX - 13, toX(qLoF)));
        const qHiX = Math.min(padL + plotW - 6, Math.max(midX + 13, toX(qHiF)));
        const qY = toY(strip.mid_gain_db * 0.5);
        qLeftEl.setAttribute("transform", `translate(${qLoX.toFixed(1)}, ${qY.toFixed(1)})`);
        qRightEl.setAttribute("transform", `translate(${qHiX.toFixed(1)}, ${qY.toFixed(1)})`);
        qSpanEl.setAttribute("x1", qLoX.toFixed(1));
        qSpanEl.setAttribute("x2", qHiX.toFixed(1));
        qSpanEl.setAttribute("y1", qY.toFixed(1));
        qSpanEl.setAttribute("y2", qY.toFixed(1));
        const showQ = selectedBand === "mid";
        qLeftEl.style.display = showQ ? "" : "none";
        qRightEl.style.display = showQ ? "" : "none";
        qSpanEl.style.display = showQ ? "" : "none";

        // Sliders & Switches
        const inGain = strip.input_gain_db ?? 0;
        if (document.activeElement !== inGainInp) inGainInp.value = String(inGain);
        setRangeFill(inGainInp);
        setBoxText(inGainVal, fmtEqDb(inGain));

        if (document.activeElement !== outGainInp) outGainInp.value = String(strip.level_db);
        setRangeFill(outGainInp);
        setBoxText(outGainVal, fmtEqDb(strip.level_db));

        const mixPct = Math.round(strip.mix * 100);
        if (document.activeElement !== mixInp) mixInp.value = String(mixPct);
        setRangeFill(mixInp);
        setBoxText(mixVal, `${mixPct} %`);

        eqSwitch.classList.toggle("on", strip.eq_enabled);
        eqSwitch.setAttribute("aria-checked", String(strip.eq_enabled));

        const phaseBoth = strip.phase_l && strip.phase_r;
        phaseSwitch.classList.toggle("on", phaseBoth);
        phaseSwitch.setAttribute("aria-checked", String(phaseBoth));
        phaseLBtn.classList.toggle("warn-pill", strip.phase_l);
        phaseRBtn.classList.toggle("warn-pill", strip.phase_r);

        // Sidebar tabs & numeric boxes
        tabBtns.forEach((b) => b.classList.toggle("active-pill", b.dataset.seqTab === selectedBand));
        const activeFreq = selectedBand === "lc" ? strip.low_cut_hz : selectedBand === "hc" ? strip.high_cut_hz : strip.mid_freq_hz;
        setBoxText(freqBox, fmtEqFreq(activeFreq));

        const isMid = selectedBand === "mid";
        gainGroup.style.display = isMid ? "" : "none";
        qGroup.style.display = isMid ? "" : "none";
        if (isMid) {
          setBoxText(gainBox, fmtEqDb(strip.mid_gain_db));
          setBoxText(qBox, strip.mid_q.toFixed(2));
        }

        scaleBtn.textContent = `${dbRange()} dB`;

        // Floating node callout
        const focus = draggingNode || hoveredNode;
        if (focus === "lc") {
          const note = freqToNoteName(strip.low_cut_hz);
          showCallout(lcX, lcY, `Low Cut · ${fmtEqFreq(strip.low_cut_hz)}${note ? ` (${note})` : ""}`, "#38bdf8");
        } else if (focus === "hc") {
          const note = freqToNoteName(strip.high_cut_hz);
          showCallout(hcX, hcY, `High Cut · ${fmtEqFreq(strip.high_cut_hz)}${note ? ` (${note})` : ""}`, "#ec4899");
        } else if (focus === "mid" || focus === "q") {
          const note = freqToNoteName(strip.mid_freq_hz);
          showCallout(
            midX,
            midY,
            `Mid · ${fmtEqFreq(strip.mid_freq_hz)}${note ? ` (${note})` : ""} · ${fmtEqDb(strip.mid_gain_db)} · Q ${strip.mid_q.toFixed(2)}`,
            "#f59e0b",
          );
        } else {
          calloutG.style.display = "none";
        }
      };

      const clientToSvg = (ev: PointerEvent | MouseEvent) => {
        const ctm = svg.getScreenCTM();
        if (ctm) {
          const pt = svg.createSVGPoint();
          pt.x = ev.clientX;
          pt.y = ev.clientY;
          const mapped = pt.matrixTransform(ctm.inverse());
          return { x: mapped.x, y: mapped.y };
        }
        const rect = svg.getBoundingClientRect();
        return {
          x: ((ev.clientX - rect.left) / Math.max(1, rect.width)) * W,
          y: ((ev.clientY - rect.top) / Math.max(1, rect.height)) * H,
        };
      };

      // Top & bottom sliders
      inGainInp.addEventListener("input", () => {
        strip.input_gain_db = Math.round(parseFloat(inGainInp.value) * 10) / 10;
        updateVisuals();
        pushLive();
      });
      inGainInp.addEventListener("change", () => {
        strip.input_gain_db = Math.round(parseFloat(inGainInp.value) * 10) / 10;
        updateVisuals();
        pushCommit();
      });
      inGainInp.addEventListener("dblclick", () => {
        strip.input_gain_db = 0;
        updateVisuals();
        pushCommit();
      });
      wireInlineBox(
        inGainVal,
        () => (strip.input_gain_db ?? 0).toFixed(1),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          strip.input_gain_db = Math.round(Math.max(-18, Math.min(18, n)) * 10) / 10;
          return true;
        },
      );

      outGainInp.addEventListener("input", () => {
        strip.level_db = Math.round(parseFloat(outGainInp.value) * 10) / 10;
        updateVisuals();
        pushLive();
      });
      outGainInp.addEventListener("change", () => {
        strip.level_db = Math.round(parseFloat(outGainInp.value) * 10) / 10;
        updateVisuals();
        pushCommit();
      });
      outGainInp.addEventListener("dblclick", () => {
        strip.level_db = 0;
        updateVisuals();
        pushCommit();
      });
      wireInlineBox(
        outGainVal,
        () => strip.level_db.toFixed(1),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          strip.level_db = Math.round(Math.max(-24, Math.min(12, n)) * 10) / 10;
          return true;
        },
      );

      mixInp.addEventListener("input", () => {
        strip.mix = Math.max(0, Math.min(1, parseFloat(mixInp.value) / 100));
        updateVisuals();
        pushLive();
      });
      mixInp.addEventListener("change", () => {
        strip.mix = Math.max(0, Math.min(1, parseFloat(mixInp.value) / 100));
        updateVisuals();
        pushCommit();
      });
      mixInp.addEventListener("dblclick", () => {
        strip.mix = 1.0;
        updateVisuals();
        pushCommit();
      });
      wireInlineBox(
        mixVal,
        () => String(Math.round(strip.mix * 100)),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          strip.mix = Math.max(0, Math.min(100, n)) / 100;
          return true;
        },
      );

      // Switches & Sidebar buttons
      eqSwitch.addEventListener("click", () => {
        strip.eq_enabled = !strip.eq_enabled;
        updateVisuals();
        pushCommit();
      });
      phaseSwitch.addEventListener("click", () => {
        const next = !(strip.phase_l && strip.phase_r);
        strip.phase_l = next;
        strip.phase_r = next;
        updateVisuals();
        pushCommit();
      });
      phaseLBtn.addEventListener("click", () => {
        strip.phase_l = !strip.phase_l;
        updateVisuals();
        pushCommit();
      });
      phaseRBtn.addEventListener("click", () => {
        strip.phase_r = !strip.phase_r;
        updateVisuals();
        pushCommit();
      });
      scaleBtn.addEventListener("click", () => {
        scaleIdx = (scaleIdx + 1) % SCALES.length;
        renderDbGrid();
        updateVisuals();
      });
      resetBtn.addEventListener("click", () => {
        strip.input_gain_db = 0;
        strip.level_db = 0;
        strip.mix = 1.0;
        strip.phase_l = false;
        strip.phase_r = false;
        strip.low_cut_hz = 20;
        strip.high_cut_hz = 20000;
        strip.mid_freq_hz = 800;
        strip.mid_gain_db = 0;
        strip.mid_q = 0.7;
        updateVisuals();
        pushCommit();
      });

      tabBtns.forEach((b) => {
        b.addEventListener("click", () => {
          selectedBand = b.dataset.seqTab as BandId;
          updateVisuals();
        });
      });

      // Editable sidebar numeric boxes
      wireInlineBox(
        freqBox,
        () => {
          const f = selectedBand === "lc" ? strip.low_cut_hz : selectedBand === "hc" ? strip.high_cut_hz : strip.mid_freq_hz;
          return String(Math.round(f));
        },
        (raw) => {
          const n = parseNumberToken(raw, true);
          if (n === null) return false;
          strip.eq_enabled = true;
          if (selectedBand === "lc") strip.low_cut_hz = Math.round(Math.max(20, Math.min(500, n)));
          else if (selectedBand === "hc") strip.high_cut_hz = Math.round(Math.max(1500, Math.min(20000, n)));
          else strip.mid_freq_hz = Math.round(Math.max(100, Math.min(8000, n)));
          return true;
        },
      );
      wireInlineBox(
        gainBox,
        () => strip.mid_gain_db.toFixed(1),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          strip.eq_enabled = true;
          strip.mid_gain_db = Math.round(Math.max(-12, Math.min(12, n)) * 10) / 10;
          return true;
        },
      );
      wireInlineBox(
        qBox,
        () => strip.mid_q.toFixed(2),
        (raw) => {
          const n = parseNumberToken(raw, false);
          if (n === null) return false;
          strip.eq_enabled = true;
          strip.mid_q = Math.round(Math.max(0.3, Math.min(6.0, n)) * 100) / 100;
          return true;
        },
      );

      // SVG hover crosshair + HUD
      svg.addEventListener("pointermove", (ev) => {
        const pt = clientToSvg(ev);
        if (pt.x < padL || pt.x > padL + plotW || pt.y < padT || pt.y > padT + plotH) {
          crossX.style.display = "none";
          crossY.style.display = "none";
          if (!draggingNode) hudTxt.textContent = "";
          return;
        }
        crossX.setAttribute("x1", pt.x.toFixed(1));
        crossX.setAttribute("x2", pt.x.toFixed(1));
        crossX.style.display = "";
        crossY.setAttribute("y1", pt.y.toFixed(1));
        crossY.setAttribute("y2", pt.y.toFixed(1));
        crossY.style.display = "";
        const f = fromX(pt.x);
        const db = fromY(pt.y);
        const note = freqToNoteName(f);
        hudTxt.textContent = `${fmtEqFreq(f)}${note ? ` · ${note}` : ""} · ${fmtEqDb(db)}`;
      });
      svg.addEventListener("pointerleave", () => {
        crossX.style.display = "none";
        crossY.style.display = "none";
        if (!draggingNode) hudTxt.textContent = "";
      });

      // Double-click empty plot to place selected band directly there
      svg.addEventListener("dblclick", (ev) => {
        const target = ev.target as Element | null;
        if (target?.closest("[data-seq-node]") || target?.closest("[data-seq-q-side]")) return;
        const pt = clientToSvg(ev);
        if (pt.x < padL || pt.x > padL + plotW || pt.y < padT || pt.y > padT + plotH) return;
        strip.eq_enabled = true;
        const f = fromX(pt.x);
        if (selectedBand === "lc") strip.low_cut_hz = snapEqFreq(f, 20, 500);
        else if (selectedBand === "hc") strip.high_cut_hz = snapEqFreq(f, 1500, 20000);
        else {
          strip.mid_freq_hz = snapEqFreq(f, 100, 8000);
          strip.mid_gain_db = Math.round(Math.max(-12, Math.min(12, fromY(pt.y))) * 10) / 10;
        }
        updateVisuals();
        pushCommit();
      });

      // Node hover bindings
      const bindHover = (el: SVGGElement, kind: BandId | "q") => {
        el.addEventListener("pointerenter", () => { hoveredNode = kind; updateVisuals(); });
        el.addEventListener("pointerleave", () => { if (hoveredNode === kind) { hoveredNode = null; updateVisuals(); } });
      };
      bindHover(lcNode, "lc");
      bindHover(midNode, "mid");
      bindHover(hcNode, "hc");
      bindHover(qLeftEl, "q");
      bindHover(qRightEl, "q");

      // Low Cut drag & dblclick reset
      lcNode.addEventListener("dblclick", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        selectedBand = "lc";
        strip.low_cut_hz = 20;
        updateVisuals();
        pushCommit();
      });
      lcNode.addEventListener("pointerdown", (downEv) => {
        if (downEv.button !== 0) return;
        downEv.preventDefault();
        downEv.stopPropagation();
        selectedBand = "lc";
        draggingNode = "lc";
        strip.eq_enabled = true;
        updateVisuals();
        const onMove = (ev: PointerEvent) => {
          const pt = clientToSvg(ev);
          strip.low_cut_hz = snapEqFreq(fromX(pt.x), 20, 500);
          updateVisuals();
          pushLive();
        };
        const onUp = () => {
          window.removeEventListener("pointermove", onMove);
          window.removeEventListener("pointerup", onUp);
          window.removeEventListener("pointercancel", onUp);
          draggingNode = null;
          updateVisuals();
          pushCommit();
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onUp);
      });

      // High Cut drag & dblclick reset
      hcNode.addEventListener("dblclick", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        selectedBand = "hc";
        strip.high_cut_hz = 20000;
        updateVisuals();
        pushCommit();
      });
      hcNode.addEventListener("pointerdown", (downEv) => {
        if (downEv.button !== 0) return;
        downEv.preventDefault();
        downEv.stopPropagation();
        selectedBand = "hc";
        draggingNode = "hc";
        strip.eq_enabled = true;
        updateVisuals();
        const onMove = (ev: PointerEvent) => {
          const pt = clientToSvg(ev);
          strip.high_cut_hz = snapEqFreq(fromX(pt.x), 1500, 20000);
          updateVisuals();
          pushLive();
        };
        const onUp = () => {
          window.removeEventListener("pointermove", onMove);
          window.removeEventListener("pointerup", onUp);
          window.removeEventListener("pointercancel", onUp);
          draggingNode = null;
          updateVisuals();
          pushCommit();
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onUp);
      });

      // Mid Bell drag (X=Freq, Y=Gain, Shift=Q, Alt=fine), wheel=Q, dblclick reset
      midNode.addEventListener("dblclick", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        selectedBand = "mid";
        strip.mid_gain_db = 0;
        strip.mid_q = 0.7;
        updateVisuals();
        pushCommit();
      });
      midNode.addEventListener(
        "wheel",
        (ev) => {
          ev.preventDefault();
          selectedBand = "mid";
          strip.eq_enabled = true;
          const delta = ev.deltaY < 0 ? 0.15 : -0.15;
          strip.mid_q = Math.round(Math.max(0.3, Math.min(6.0, strip.mid_q + delta)) * 20) / 20;
          updateVisuals();
          pushLive();
          scheduleWheelCommit();
        },
        { passive: false },
      );
      midNode.addEventListener("pointerdown", (downEv) => {
        if (downEv.button !== 0) return;
        downEv.preventDefault();
        downEv.stopPropagation();
        selectedBand = "mid";
        draggingNode = "mid";
        strip.eq_enabled = true;
        midNode.style.cursor = "grabbing";
        const startY = downEv.clientY;
        const startQ = strip.mid_q;
        const startFreq = strip.mid_freq_hz;
        const startGain = strip.mid_gain_db;
        const startPt = clientToSvg(downEv);
        updateVisuals();
        const onMove = (ev: PointerEvent) => {
          const pt = clientToSvg(ev);
          if (ev.shiftKey) {
            const dq = (startY - ev.clientY) * 0.025;
            strip.mid_q = Math.round(Math.max(0.3, Math.min(6.0, startQ + dq)) * 20) / 20;
          } else if (ev.altKey) {
            const dx = (pt.x - startPt.x) * 0.22;
            const dy = (pt.y - startPt.y) * 0.22;
            strip.mid_freq_hz = snapEqFreq(fromX(toX(startFreq) + dx), 100, 8000);
            const fineGain = startGain - (dy / plotH) * (2 * dbRange());
            strip.mid_gain_db = Math.round(Math.max(-12, Math.min(12, fineGain)) * 10) / 10;
          } else {
            strip.mid_freq_hz = snapEqFreq(fromX(pt.x), 100, 8000);
            strip.mid_gain_db = Math.round(Math.max(-12, Math.min(12, fromY(pt.y))) * 10) / 10;
          }
          updateVisuals();
          pushLive();
        };
        const onUp = () => {
          window.removeEventListener("pointermove", onMove);
          window.removeEventListener("pointerup", onUp);
          window.removeEventListener("pointercancel", onUp);
          midNode.style.cursor = "grab";
          draggingNode = null;
          updateVisuals();
          pushCommit();
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onUp);
      });

      // Mid Q diamond side-handles drag
      for (const [handleEl, side] of [[qLeftEl, "left"], [qRightEl, "right"]] as const) {
        handleEl.addEventListener("pointerdown", (downEv) => {
          if (downEv.button !== 0) return;
          downEv.preventDefault();
          downEv.stopPropagation();
          selectedBand = "mid";
          draggingNode = "q";
          strip.eq_enabled = true;
          updateVisuals();
          const onMove = (ev: PointerEvent) => {
            const pt = clientToSvg(ev);
            strip.mid_q = qFromBandwidthHandle(strip.mid_freq_hz, fromX(pt.x), side, 0.3, 6.0);
            updateVisuals();
            pushLive();
          };
          const onUp = () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onUp);
            draggingNode = null;
            updateVisuals();
            pushCommit();
          };
          window.addEventListener("pointermove", onMove);
          window.addEventListener("pointerup", onUp);
          window.addEventListener("pointercancel", onUp);
        });
      }

      // Keyboard nudging inside Slot EQ modal
      keyHandler = (ke: KeyboardEvent) => {
        const tag = (ke.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        let changed = false;
        if (ke.key === "ArrowLeft" || ke.key === "ArrowRight") {
          const factor = ke.shiftKey ? 1.08 : 1.02;
          const dir = ke.key === "ArrowRight" ? factor : 1 / factor;
          strip.eq_enabled = true;
          if (selectedBand === "lc") strip.low_cut_hz = snapEqFreq(strip.low_cut_hz * dir, 20, 500);
          else if (selectedBand === "hc") strip.high_cut_hz = snapEqFreq(strip.high_cut_hz * dir, 1500, 20000);
          else strip.mid_freq_hz = snapEqFreq(strip.mid_freq_hz * dir, 100, 8000);
          changed = true;
        } else if ((ke.key === "ArrowUp" || ke.key === "ArrowDown") && selectedBand === "mid") {
          const step = ke.shiftKey ? 1.0 : 0.2;
          strip.eq_enabled = true;
          strip.mid_gain_db = Math.round(Math.max(-12, Math.min(12, strip.mid_gain_db + (ke.key === "ArrowUp" ? step : -step))) * 10) / 10;
          changed = true;
        } else if ((ke.key === "[" || ke.key === "]") && selectedBand === "mid") {
          const step = ke.shiftKey ? 0.3 : 0.1;
          strip.eq_enabled = true;
          strip.mid_q = Math.round(Math.max(0.3, Math.min(6.0, strip.mid_q + (ke.key === "]" ? step : -step))) * 20) / 20;
          changed = true;
        }
        if (changed) {
          ke.preventDefault();
          updateVisuals();
          pushLive();
          scheduleWheelCommit();
        }
      };
      window.addEventListener("keydown", keyHandler);

      renderDbGrid();
      updateVisuals();
    },
    true,
    "rigfoundry.modalSize.slotEq",
    () => {
      if (keyHandler) {
        window.removeEventListener("keydown", keyHandler);
        keyHandler = null;
      }
      if (dirtyUncommitted || wheelCommitTimer !== null) {
        pushCommit();
      }
    },
  );
}

// ---- 4. Footswitches, Scenes, Expression Pedals & MIDI Learn Modal ----
export function openAssignModal(initialState: FullStateDto) {
  let state: FullStateDto = initialState;
  let switches: FootswitchAssignment[] = JSON.parse(JSON.stringify(state.rig.footswitches || []));
  if (switches.length === 0) {
    switches = [{ index: 0, label: "FS 1", color: "#3ddc97", mode: "none", target_slot: null, scene_slots: {} }];
  }
  let pedals: ExpressionPedalAssignment[] = JSON.parse(JSON.stringify(state.rig.expression_pedals || []));

  const palette: [string, string][] = [
    ["#3ddc97", "Mint"],
    ["#3b82f6", "Blue"],
    ["#f59e0b", "Amber"],
    ["#ec4899", "Pink"],
    ["#a855f7", "Purple"],
    ["#ef4444", "Red"],
    ["#06b6d4", "Cyan"],
    ["#84cc16", "Lime"],
    ["#14b8a6", "Teal"],
    ["#f97316", "Orange"],
  ];

  const makeDefaultSwitch = (idx: number): FootswitchAssignment => ({
    index: idx,
    label: `FS ${idx + 1}`,
    color: palette[idx % palette.length][0],
    mode: "none",
    target_slot: null,
    scene_slots: {},
  });

  const makeDefaultPedal = (idx: number): ExpressionPedalAssignment =>
    idx === 0
      ? {
          index: 0,
          label: "EXP 1",
          color: "#3ddc97",
          mode: "output_level",
          target_slot: null,
          target_param: null,
          min_value: -48,
          max_value: 0,
          value: 1,
          auto_engage: false,
          auto_engage_mode: "heel_down",
          auto_engage_position: 0.05,
          auto_engage_delay_ms: 300,
        }
      : {
          index: idx,
          label: `EXP ${idx + 1}`,
          color: "#3b82f6",
          mode: "none",
          target_slot: null,
          target_param: null,
          min_value: 0,
          max_value: 1,
          value: 0.5,
          auto_engage: false,
          auto_engage_mode: "heel_down",
          auto_engage_position: 0.05,
          auto_engage_delay_ms: 300,
        };

  const findBindingBadge = (matchType: string, idx?: number): string | null => {
    const b = state.config.midi_bindings.find(
      (x) => x.target?.type === matchType && (idx === undefined || x.target?.index === idx),
    );
    if (!b) return null;
    if (b.trigger.kind === "cc") return `CC ${b.trigger.controller}`;
    if (b.trigger.kind === "note") return `Note ${b.trigger.note}`;
    if (b.trigger.kind === "program_change") return `PC ${b.trigger.program}`;
    return b.trigger.kind.toUpperCase();
  };

  openModalShell(
    "Perform & MIDI Assignments",
    (body) => {
      const saveAll = () => {
        switches.forEach((s, i) => { s.index = i; });
        pedals.forEach((p, i) => { p.index = i; });
        return apiPost("/api/footswitches/save", {
          footswitches: switches,
          expression_pedals: pedals,
        }).catch(() => {});
      };

      const refreshMidiState = async () => {
        try {
          state = await getState();
          render();
        } catch {
          // ignore
        }
      };

      const render = () => {
        const restoreScroll = beginModalRender(body);
        const slotOpts = state.rig.slots
          .map((s, i) => (s ? `<option value="${i}">Slot ${i + 1}: ${escapeHtml(slotDisplayName(s))}</option>` : ""))
          .join("");

        body.innerHTML = `
          <div class="section-bar" style="margin-top:0">
            <span class="section-title">Stage Footswitches &amp; Scenes (${switches.length})</span>
            <div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap">
              <span class="label-xs">Keys 1–9, 0 in /perform</span>
              <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px">
                <span class="label-xs">Switches</span>
                <select class="select-field" id="fsCountSel" style="padding:4px 8px;font-size:12px">
                  ${[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
                    .map((n) => `<option value="${n}" ${switches.length === n ? "selected" : ""}>${n}</option>`)
                    .join("")}
                </select>
              </label>
            </div>
          </div>

          <div class="fs-assign-grid">
            ${switches
              .map((fs, idx) => {
                const midiBadge = findBindingBadge("footswitch", idx);
                const sceneChips =
                  fs.mode === "scene"
                    ? `<div class="scene-slot-chips">
                        ${state.rig.slots
                          .map((sl, si) => {
                            if (!sl) return "";
                            const st: SceneSlotState = fs.scene_slots[String(si)] || "no_change";
                            const cls = st === "on" ? "on" : st === "off" ? "off" : "";
                            return `<button type="button" class="scene-chip ${cls}" data-fs="${idx}" data-slot="${si}" title="Click to cycle: No Change → ON → OFF">${escapeHtml(slotDisplayName(sl))}: ${st === "no_change" ? "—" : st.toUpperCase()}</button>`;
                          })
                          .join("")}
                      </div>`
                    : "";

                return `
                  <div class="fs-card" style="border-top:3px solid ${escapeHtml(fs.color)}">
                    <div style="display:flex;gap:6px;align-items:center">
                      <span class="pill">FS ${idx + 1}</span>
                      <input class="input-field" data-fs-label="${idx}" value="${escapeHtml(fs.label)}" style="flex:1;min-width:0;padding:4px 8px;font-size:12px" />
                      <select class="select-field" data-fs-color="${idx}" style="padding:4px 6px;font-size:11px;width:72px">
                        ${palette.map(([hex, name]) => `<option value="${hex}" ${fs.color === hex ? "selected" : ""}>${name}</option>`).join("")}
                      </select>
                      <button type="button" class="btn ${midiBadge ? "active-pill" : ""}" data-learn='{"type":"footswitch","index":${idx}}' style="padding:3px 7px;font-size:10px" title="MIDI Learn FS ${idx + 1}">${midiBadge ? escapeHtml(midiBadge) : "MIDI"}</button>
                    </div>
                    <div style="display:flex;gap:6px;align-items:center">
                      <select class="select-field" data-fs-mode="${idx}" style="padding:5px 8px;font-size:12px">
                        <option value="stomp" ${fs.mode === "stomp" ? "selected" : ""}>Stomp (Toggle Slot)</option>
                        <option value="scene" ${fs.mode === "scene" ? "selected" : ""}>Scene (Multi-Slot)</option>
                        <option value="none" ${fs.mode === "none" ? "selected" : ""}>Unassigned</option>
                      </select>
                      ${
                        fs.mode === "stomp"
                          ? `<select class="select-field" data-fs-target="${idx}" style="flex:1;min-width:0;padding:5px 8px;font-size:12px">
                              <option value="">Choose slot…</option>${slotOpts}
                            </select>`
                          : ""
                      }
                    </div>
                    ${sceneChips}
                  </div>
                `;
              })
              .join("")}
          </div>

          <div class="strip-divider">
            <div class="section-bar" style="margin-top:0">
              <span class="section-title">Expression Pedals (${pedals.length})</span>
              <div style="display:flex;gap:8px;align-items:center">
                <span class="label-xs">Count</span>
                <div class="seg" id="expCountSeg">
                  ${[0, 1, 2]
                    .map((n) => `<button type="button" data-exp-count="${n}" class="${pedals.length === n ? "active" : ""}">${n}</button>`)
                    .join("")}
                </div>
              </div>
            </div>

            ${
              pedals.length === 0
                ? `<div class="label-xs" style="padding:8px 4px;opacity:.8">No expression pedals configured for this rig. Choose <strong>1</strong> or <strong>2</strong> above to assign hardware or touch expression pedals.</div>`
                : `<div class="exp-assign-grid">
                    ${pedals
                      .map((ep, idx) => {
                        const midiBadge = findBindingBadge("expression_pedal", idx);
                        const slotBlock = ep.target_slot !== null ? state.rig.slots[ep.target_slot] : null;
                        const slotRt = ep.target_slot !== null ? state.slot_runtimes[ep.target_slot] : null;
                        const paramOpts = (slotRt?.params || [])
                          .map((p) => {
                            const custom = slotBlock?.param_labels?.[String(p.index)];
                            const lbl = custom ? `${custom} (${p.name})` : p.name;
                            return `<option value="${p.index}" ${ep.target_param === p.index ? "selected" : ""}>${escapeHtml(lbl)}</option>`;
                          })
                          .join("");
                        const isVol = ep.mode === "output_level";
                        const isParam = ep.mode === "slot_param";
                        const minDisplay = isVol ? ep.min_value.toFixed(1) : Math.round(ep.min_value * 100).toString();
                        const maxDisplay = isVol ? ep.max_value.toFixed(1) : Math.round(ep.max_value * 100).toString();
                        const liveReadout = isVol
                          ? `${(ep.min_value + (ep.max_value - ep.min_value) * ep.value).toFixed(1)} dB`
                          : `${Math.round(ep.value * 100)} %`;

                        return `
                          <div class="fs-card" style="border-top:3px solid ${escapeHtml(ep.color)}">
                            <div style="display:flex;gap:6px;align-items:center">
                              <span class="pill">EXP ${idx + 1}</span>
                              <input class="input-field" data-ep-label="${idx}" value="${escapeHtml(ep.label)}" style="flex:1;min-width:0;padding:4px 8px;font-size:12px" />
                              <select class="select-field" data-ep-color="${idx}" style="padding:4px 6px;font-size:11px;width:72px">
                                ${palette.map(([hex, name]) => `<option value="${hex}" ${ep.color === hex ? "selected" : ""}>${name}</option>`).join("")}
                              </select>
                              <button type="button" class="btn ${midiBadge ? "active-pill" : ""}" data-learn='{"type":"expression_pedal","index":${idx}}' style="padding:3px 7px;font-size:10px" title="MIDI Learn EXP ${idx + 1} pedal">${midiBadge ? escapeHtml(midiBadge) : "MIDI"}</button>
                            </div>

                            <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap">
                              <select class="select-field" data-ep-mode="${idx}" style="padding:5px 8px;font-size:12px">
                                <option value="output_level" ${isVol ? "selected" : ""}>Output Volume (dB)</option>
                                <option value="slot_param" ${isParam ? "selected" : ""}>Slot Parameter</option>
                                <option value="none" ${ep.mode === "none" ? "selected" : ""}>Unassigned</option>
                              </select>
                              ${
                                isParam
                                  ? `<select class="select-field" data-ep-slot="${idx}" style="flex:1;min-width:120px;padding:5px 8px;font-size:12px">
                                      <option value="">Choose slot…</option>${slotOpts}
                                    </select>
                                    <select class="select-field" data-ep-param="${idx}" style="flex:1;min-width:130px;padding:5px 8px;font-size:12px" ${ep.target_slot === null ? "disabled" : ""}>
                                      <option value="">Choose parameter…</option>${paramOpts}
                                    </select>`
                                  : ""
                              }
                            </div>

                            ${
                              ep.mode !== "none"
                                ? `<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap">
                                    <label style="display:inline-flex;align-items:center;gap:5px;font-size:11px;color:var(--muted)">
                                      <span>Heel ${isVol ? "(dB)" : "(%)"}</span>
                                      <input type="number" class="input-field" data-ep-min="${idx}" value="${minDisplay}"
                                        min="${isVol ? -48 : 0}" max="${isVol ? 12 : 100}" step="${isVol ? 0.5 : 1}"
                                        style="width:68px;padding:3px 6px;font-size:12px;text-align:center" />
                                    </label>
                                    <label style="display:inline-flex;align-items:center;gap:5px;font-size:11px;color:var(--muted)">
                                      <span>Toe ${isVol ? "(dB)" : "(%)"}</span>
                                      <input type="number" class="input-field" data-ep-max="${idx}" value="${maxDisplay}"
                                        min="${isVol ? -48 : 0}" max="${isVol ? 12 : 100}" step="${isVol ? 0.5 : 1}"
                                        style="width:68px;padding:3px 6px;font-size:12px;text-align:center" />
                                    </label>
                                      <div style="display:flex;align-items:center;gap:6px;flex:1;min-width:130px">
                                        <input type="range" data-ep-test="${idx}" min="0" max="1" step="0.005" value="${ep.value}"
                                          style="flex:1;accent-color:${escapeHtml(ep.color)}" title="Sweep pedal live (Heel → Toe)" />
                                        <strong data-ep-readout="${idx}" style="font-size:11px;min-width:48px;text-align:right;font-variant-numeric:tabular-nums">${liveReadout}</strong>
                                      </div>
                                    </div>`
                                : ""
                            }

                            ${
                              isParam
                                ? (() => {
                                    const aeOn = !!ep.auto_engage;
                                    const aeMode = ep.auto_engage_mode === "toe_down" ? "toe_down" : "heel_down";
                                    const aePosPct = Math.round((ep.auto_engage_position ?? 0.05) * 100);
                                    const aeDelay = ep.auto_engage_delay_ms ?? 300;
                                    return `
                                      <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;padding-top:6px;border-top:1px dashed var(--line)">
                                        <label style="display:inline-flex;align-items:center;gap:5px;font-size:11px;font-weight:600;color:${aeOn ? "var(--accent)" : "var(--muted)"};cursor:pointer">
                                          <input type="checkbox" data-ep-ae="${idx}" ${aeOn ? "checked" : ""} />
                                          Auto-Engage Block
                                        </label>
                                        ${
                                          aeOn
                                            ? `<select class="select-field" data-ep-ae-mode="${idx}" style="padding:3px 6px;font-size:11px">
                                                 <option value="heel_down" ${aeMode === "heel_down" ? "selected" : ""}>Bypass at Heel</option>
                                                 <option value="toe_down" ${aeMode === "toe_down" ? "selected" : ""}>Bypass at Toe</option>
                                               </select>
                                               <label style="display:inline-flex;align-items:center;gap:4px;font-size:11px;color:var(--muted)" title="Pedal threshold % where block bypasses">
                                                 <span>Park</span>
                                                 <input type="number" class="input-field" data-ep-ae-pos="${idx}" value="${aePosPct}" min="0" max="100" step="1"
                                                   style="width:52px;padding:2px 5px;font-size:11px;text-align:center" />
                                                 <span>%</span>
                                               </label>
                                               <label style="display:inline-flex;align-items:center;gap:4px;font-size:11px;color:var(--muted)" title="Delay before bypassing after returning to park zone">
                                                 <span>Delay</span>
                                                 <input type="number" class="input-field" data-ep-ae-delay="${idx}" value="${aeDelay}" min="0" max="2000" step="50"
                                                   style="width:62px;padding:2px 5px;font-size:11px;text-align:center" />
                                                 <span>ms</span>
                                               </label>`
                                            : ""
                                        }
                                      </div>
                                    `;
                                  })()
                                : ""
                            }
                          </div>
                        `;
                      })
                      .join("")}
                  </div>`
            }
          </div>

          <div class="strip-divider">
            <div class="section-bar" style="margin-top:0">
              <span class="section-title">Hardware MIDI Controller &amp; MIDI Learn</span>
              <div style="display:flex;gap:8px;align-items:center">
                <select class="select-field" id="midiPortSel" style="padding:5px 8px;font-size:12px">
                  <option value="">Disconnected</option>
                  ${state.midi_ports.map((p) => `<option value="${escapeHtml(p.name)}" ${state.midi_connected === p.name ? "selected" : ""}>${escapeHtml(p.name)}</option>`).join("")}
                </select>
                ${state.midi_learn_target ? `<button type="button" class="btn warn-pill" id="cancelLearn">Listening… Click to Cancel</button>` : ""}
              </div>
            </div>

            <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;padding:9px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:9px;margin-bottom:10px">
              <span class="label-xs">Program Change (PC) Auto-Recall</span>
              <select class="select-field" id="midiPcMode" style="padding:4px 8px;font-size:12px">
                <option value="setlist" ${(state.config.midi_pc_mode || "setlist") === "setlist" ? "selected" : ""}>Active Setlist (PC 0..127 → Slot order)</option>
                <option value="all_rigs" ${state.config.midi_pc_mode === "all_rigs" ? "selected" : ""}>All Rigs (PC 0..127 → Rig order)</option>
                <option value="bindings_only" ${state.config.midi_pc_mode === "bindings_only" ? "selected" : ""}>Explicit Bindings Only</option>
              </select>
              <select class="select-field" id="midiPcChan" style="padding:4px 8px;font-size:12px" title="MIDI channel filter for auto PC recall">
                <option value="0" ${(state.config.midi_pc_channel || 0) === 0 ? "selected" : ""}>Any Channel (Omni)</option>
                ${Array.from({ length: 16 }, (_, i) => i + 1)
                  .map((ch) => `<option value="${ch}" ${state.config.midi_pc_channel === ch ? "selected" : ""}>Ch ${ch}</option>`)
                  .join("")}
              </select>
            </div>

            <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;padding:9px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:9px;margin-bottom:10px">
              <span class="label-xs">Bind Rig / Setlist</span>
              <select class="select-field" id="pcTargetKind" style="padding:4px 8px;font-size:12px">
                <option value="load_rig">Load Rig</option>
                <option value="select_setlist">Select Setlist</option>
              </select>
              <select class="select-field" id="pcRigSel" style="padding:4px 8px;font-size:12px;max-width:210px">
                ${state.rigs.map((r) => `<option value="${escapeHtml(r.id)}" ${r.id === state.rig.id ? "selected" : ""}>${escapeHtml(r.name)}</option>`).join("")}
              </select>
              <select class="select-field" id="pcSetlistSel" style="padding:4px 8px;font-size:12px;max-width:210px;display:none">
                <option value="">All Rigs</option>
                ${state.setlists.map((sl) => `<option value="${escapeHtml(sl.id)}">${escapeHtml(sl.name)}</option>`).join("")}
              </select>
              <select class="select-field" id="pcBindChan" style="padding:4px 6px;font-size:12px" title="MIDI Channel">
                ${Array.from({ length: 16 }, (_, i) => i + 1)
                  .map((ch) => `<option value="${ch}">Ch ${ch}</option>`)
                  .join("")}
              </select>
              <label style="display:inline-flex;align-items:center;gap:4px;font-size:12px;color:var(--muted)">
                <span>PC</span>
                <input type="number" class="input-field" id="pcBindNum" value="0" min="0" max="127" style="width:62px;padding:4px 6px;font-size:12px;text-align:center" />
              </label>
              <button type="button" class="btn primary" id="pcBindAddBtn" style="padding:5px 10px;font-size:12px">+ Bind PC</button>
              <button type="button" class="btn" id="pcBindLearnBtn" style="padding:5px 10px;font-size:12px" title="Press a PC/CC/Note on your MIDI controller to learn">Learn MIDI</button>
            </div>

            <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;padding:9px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:9px;margin-bottom:10px">
              <span class="label-xs">Tap Tempo MIDI CC</span>
              <select class="select-field" id="tapCcChan" style="padding:4px 6px;font-size:12px" title="MIDI Channel">
                ${Array.from({ length: 16 }, (_, i) => i + 1)
                  .map((ch) => `<option value="${ch}">Ch ${ch}</option>`)
                  .join("")}
              </select>
              <label style="display:inline-flex;align-items:center;gap:4px;font-size:12px;color:var(--muted)">
                <span>CC</span>
                <input type="number" class="input-field" id="tapCcNum" value="64" min="0" max="127" style="width:62px;padding:4px 6px;font-size:12px;text-align:center" title="MIDI CC number (standard tap tempo default is CC 64)" />
              </label>
              <button type="button" class="btn primary" id="tapCcAddBtn" style="padding:5px 10px;font-size:12px">+ Bind CC</button>
              <button type="button" class="btn" id="tapCcLearnBtn" style="padding:5px 10px;font-size:12px" title="Step on a MIDI CC footswitch to assign Tap Tempo">Learn MIDI</button>
            </div>

            <div style="display:flex;gap:6px;flex-wrap:wrap;margin-bottom:10px">
              ${(() => {
                const prevBadge = findBindingBadge("rig_prev");
                const nextBadge = findBindingBadge("rig_next");
                const tunerBadge = findBindingBadge("tuner_toggle");
                const tapBadge = findBindingBadge("tap_tempo");
                const volBadge = findBindingBadge("output_level");
                return `
                  <button type="button" class="btn ${prevBadge ? "active-pill" : ""}" data-learn='{"type":"rig_prev"}'>Learn: Prev Rig${prevBadge ? ` (${escapeHtml(prevBadge)})` : ""}</button>
                  <button type="button" class="btn ${nextBadge ? "active-pill" : ""}" data-learn='{"type":"rig_next"}'>Learn: Next Rig${nextBadge ? ` (${escapeHtml(nextBadge)})` : ""}</button>
                  <button type="button" class="btn ${tunerBadge ? "active-pill" : ""}" data-learn='{"type":"tuner_toggle"}'>Learn: Tuner${tunerBadge ? ` (${escapeHtml(tunerBadge)})` : ""}</button>
                  <button type="button" class="btn ${tapBadge ? "active-pill" : ""}" data-learn='{"type":"tap_tempo"}'>Learn: Tap Tempo${tapBadge ? ` (${escapeHtml(tapBadge)})` : ""}</button>
                  ${switches.map((_, i) => `<button type="button" class="btn" data-learn='{"type":"footswitch","index":${i}}'>Learn: FS ${i + 1}</button>`).join("")}
                  ${pedals.map((_, i) => `<button type="button" class="btn" data-learn='{"type":"expression_pedal","index":${i}}'>Learn: EXP ${i + 1}</button>`).join("")}
                  <button type="button" class="btn ${volBadge ? "active-pill" : ""}" data-learn='{"type":"output_level","min_db":-24,"max_db":6}'>Learn: Master Vol${volBadge ? ` (${escapeHtml(volBadge)})` : ""}</button>
                `;
              })()}
            </div>

            <div style="display:flex;flex-direction:column;gap:5px">
              ${
                state.config.midi_bindings.length === 0
                  ? `<div class="label-xs" style="padding:6px">No MIDI bindings yet. Click any "MIDI" or "Learn" button above (or the "M" badge on any plugin knob) and step on your MIDI controller or move an expression pedal.</div>`
                  : state.config.midi_bindings
                      .map(
                        (b) => `<div class="midi-row">
                          <span>${escapeHtml(b.label)}</span>
                          <span class="pill">${escapeHtml(b.trigger.kind.toUpperCase())} Ch ${b.trigger.channel}</span>
                          <button type="button" class="btn danger" style="padding:3px 8px;font-size:11px" data-del-midi="${b.id}">Remove</button>
                        </div>`,
                      )
                      .join("")
              }
            </div>
          </div>
        `;

        // Sync footswitch target select values
        switches.forEach((fs, idx) => {
          const sel = body.querySelector<HTMLSelectElement>(`[data-fs-target="${idx}"]`);
          if (sel && fs.target_slot !== null) sel.value = String(fs.target_slot);
        });
        // Sync expression pedal slot select values
        pedals.forEach((ep, idx) => {
          const slotSel = body.querySelector<HTMLSelectElement>(`[data-ep-slot="${idx}"]`);
          if (slotSel && ep.target_slot !== null) slotSel.value = String(ep.target_slot);
        });

        // Switch count 1..10
        body.querySelector<HTMLSelectElement>("#fsCountSel")?.addEventListener("change", (e) => {
          const nextCount = Math.max(1, Math.min(16, parseInt((e.target as HTMLSelectElement).value, 10) || 6));
          while (switches.length < nextCount) switches.push(makeDefaultSwitch(switches.length));
          if (switches.length > nextCount) switches = switches.slice(0, nextCount);
          saveAll();
          render();
        });

        // Expression pedal count 0..2
        body.querySelectorAll<HTMLButtonElement>("#expCountSeg button").forEach((btn) => {
          btn.addEventListener("click", () => {
            const nextCount = Math.max(0, Math.min(2, parseInt(btn.dataset.expCount!, 10) || 0));
            while (pedals.length < nextCount) pedals.push(makeDefaultPedal(pedals.length));
            if (pedals.length > nextCount) pedals = pedals.slice(0, nextCount);
            saveAll();
            render();
          });
        });

        // Footswitch card bindings
        body.querySelectorAll<HTMLInputElement>("[data-fs-label]").forEach((inp) => {
          inp.addEventListener("change", () => {
            switches[parseInt(inp.dataset.fsLabel!, 10)].label = inp.value;
            saveAll();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-fs-color]").forEach((sel) => {
          sel.addEventListener("change", () => {
            switches[parseInt(sel.dataset.fsColor!, 10)].color = sel.value;
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-fs-mode]").forEach((sel) => {
          sel.addEventListener("change", () => {
            switches[parseInt(sel.dataset.fsMode!, 10)].mode = sel.value;
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-fs-target]").forEach((sel) => {
          sel.addEventListener("change", () => {
            switches[parseInt(sel.dataset.fsTarget!, 10)].target_slot = sel.value === "" ? null : parseInt(sel.value, 10);
            saveAll();
          });
        });
        body.querySelectorAll<HTMLButtonElement>(".scene-chip").forEach((chip) => {
          chip.addEventListener("click", () => {
            const fi = parseInt(chip.dataset.fs!, 10);
            const si = chip.dataset.slot!;
            const cur: SceneSlotState = switches[fi].scene_slots[si] || "no_change";
            const next: SceneSlotState = cur === "no_change" ? "on" : cur === "on" ? "off" : "no_change";
            switches[fi].scene_slots[si] = next;
            saveAll();
            render();
          });
        });

        // Expression pedal card bindings
        body.querySelectorAll<HTMLInputElement>("[data-ep-label]").forEach((inp) => {
          inp.addEventListener("change", () => {
            pedals[parseInt(inp.dataset.epLabel!, 10)].label = inp.value;
            saveAll();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-ep-color]").forEach((sel) => {
          sel.addEventListener("change", () => {
            pedals[parseInt(sel.dataset.epColor!, 10)].color = sel.value;
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-ep-mode]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const idx = parseInt(sel.dataset.epMode!, 10);
            const nextMode = sel.value;
            const ep = pedals[idx];
            ep.mode = nextMode;
            if (nextMode === "output_level") {
              ep.min_value = -48;
              ep.max_value = 0;
              ep.value = 1;
            } else if (nextMode === "slot_param") {
              ep.min_value = 0;
              ep.max_value = 1;
              if (ep.target_slot === null) {
                const firstPopulated = state.rig.slots.findIndex((s) => s !== null);
                ep.target_slot = firstPopulated >= 0 ? firstPopulated : null;
              }
              if (ep.target_slot !== null && ep.target_param === null) {
                ep.target_param = state.slot_runtimes[ep.target_slot]?.params?.[0]?.index ?? 0;
              }
            }
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-ep-slot]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const idx = parseInt(sel.dataset.epSlot!, 10);
            const nextSlot = sel.value === "" ? null : parseInt(sel.value, 10);
            pedals[idx].target_slot = nextSlot;
            pedals[idx].target_param =
              nextSlot !== null ? (state.slot_runtimes[nextSlot]?.params?.[0]?.index ?? 0) : null;
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-ep-param]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const idx = parseInt(sel.dataset.epParam!, 10);
            pedals[idx].target_param = sel.value === "" ? null : parseInt(sel.value, 10);
            saveAll();
          });
        });
        body.querySelectorAll<HTMLInputElement>("[data-ep-min]").forEach((inp) => {
          inp.addEventListener("change", () => {
            const idx = parseInt(inp.dataset.epMin!, 10);
            const ep = pedals[idx];
            const v = parseFloat(inp.value);
            if (!Number.isFinite(v)) return;
            ep.min_value = ep.mode === "output_level" ? Math.max(-48, Math.min(12, v)) : Math.max(0, Math.min(100, v)) / 100;
            saveAll();
          });
        });
        body.querySelectorAll<HTMLInputElement>("[data-ep-max]").forEach((inp) => {
          inp.addEventListener("change", () => {
            const idx = parseInt(inp.dataset.epMax!, 10);
            const ep = pedals[idx];
            const v = parseFloat(inp.value);
            if (!Number.isFinite(v)) return;
            ep.max_value = ep.mode === "output_level" ? Math.max(-48, Math.min(12, v)) : Math.max(0, Math.min(100, v)) / 100;
            saveAll();
          });
        });
        body.querySelectorAll<HTMLInputElement>("[data-ep-test]").forEach((inp) => {
          const idx = parseInt(inp.dataset.epTest!, 10);
          const readout = body.querySelector<HTMLElement>(`[data-ep-readout="${idx}"]`);
          const updateSweep = (live: boolean) => {
            const ep = pedals[idx];
            ep.value = Math.max(0, Math.min(1, parseFloat(inp.value)));
            if (readout) {
              readout.textContent =
                ep.mode === "output_level"
                  ? `${(ep.min_value + (ep.max_value - ep.min_value) * ep.value).toFixed(1)} dB`
                  : `${Math.round(ep.value * 100)} %`;
            }
            apiPost("/api/expression/move", { index: idx, value: ep.value, live }).catch(() => {});
          };
          inp.addEventListener("input", () => updateSweep(true));
          inp.addEventListener("change", () => updateSweep(false));
        });

        // Expression pedal Auto-Engage controls
        body.querySelectorAll<HTMLInputElement>("[data-ep-ae]").forEach((cb) => {
          cb.addEventListener("change", () => {
            const idx = parseInt(cb.dataset.epAe!, 10);
            pedals[idx].auto_engage = cb.checked;
            if (pedals[idx].auto_engage_mode !== "heel_down" && pedals[idx].auto_engage_mode !== "toe_down") {
              pedals[idx].auto_engage_mode = "heel_down";
            }
            if (pedals[idx].auto_engage_position === undefined) {
              pedals[idx].auto_engage_position = 0.05;
            }
            if (pedals[idx].auto_engage_delay_ms === undefined) {
              pedals[idx].auto_engage_delay_ms = 300;
            }
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLSelectElement>("[data-ep-ae-mode]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const idx = parseInt(sel.dataset.epAeMode!, 10);
            const nextMode = sel.value === "toe_down" ? "toe_down" : "heel_down";
            pedals[idx].auto_engage_mode = nextMode;
            // Flip default park threshold sensibly when switching heel <-> toe
            const curPos = pedals[idx].auto_engage_position ?? 0.05;
            if (nextMode === "toe_down" && curPos < 0.5) pedals[idx].auto_engage_position = 0.95;
            if (nextMode === "heel_down" && curPos > 0.5) pedals[idx].auto_engage_position = 0.05;
            saveAll();
            render();
          });
        });
        body.querySelectorAll<HTMLInputElement>("[data-ep-ae-pos]").forEach((inp) => {
          inp.addEventListener("change", () => {
            const idx = parseInt(inp.dataset.epAePos!, 10);
            const v = parseFloat(inp.value);
            if (!Number.isFinite(v)) return;
            pedals[idx].auto_engage_position = Math.max(0, Math.min(100, v)) / 100;
            saveAll();
          });
        });
        body.querySelectorAll<HTMLInputElement>("[data-ep-ae-delay]").forEach((inp) => {
          inp.addEventListener("change", () => {
            const idx = parseInt(inp.dataset.epAeDelay!, 10);
            const v = parseInt(inp.value, 10);
            if (!Number.isFinite(v)) return;
            pedals[idx].auto_engage_delay_ms = Math.max(0, Math.min(2000, v));
            saveAll();
          });
        });

        // MIDI Program Change auto-recall & explicit Rig/Setlist PC binding controls
        const syncPcConfig = async () => {
          const mode = body.querySelector<HTMLSelectElement>("#midiPcMode")?.value || "setlist";
          const channel = parseInt(body.querySelector<HTMLSelectElement>("#midiPcChan")?.value || "0", 10) || 0;
          await apiPost("/api/midi/pc-config", { mode, channel });
          state = await getState();
          showToast(
            mode === "bindings_only"
              ? "MIDI PC auto-recall disabled (explicit bindings only)"
              : `MIDI PC auto-recall: ${mode === "setlist" ? "Active Setlist" : "All Rigs"} (${channel === 0 ? "Omni" : `Ch ${channel}`})`,
            true,
          );
        };
        body.querySelector("#midiPcMode")?.addEventListener("change", syncPcConfig);
        body.querySelector("#midiPcChan")?.addEventListener("change", syncPcConfig);

        const pcKindSel = body.querySelector<HTMLSelectElement>("#pcTargetKind");
        const pcRigSel = body.querySelector<HTMLSelectElement>("#pcRigSel");
        const pcSlSel = body.querySelector<HTMLSelectElement>("#pcSetlistSel");
        pcKindSel?.addEventListener("change", () => {
          const isSl = pcKindSel.value === "select_setlist";
          if (pcRigSel) pcRigSel.style.display = isSl ? "none" : "";
          if (pcSlSel) pcSlSel.style.display = isSl ? "" : "none";
        });

        const buildPcTarget = () => {
          if (pcKindSel?.value === "select_setlist") {
            const val = pcSlSel?.value || "";
            return { type: "select_setlist", setlist_id: val || null };
          }
          return { type: "load_rig", rig_id: pcRigSel?.value || state.rig.id };
        };

        body.querySelector("#pcBindAddBtn")?.addEventListener("click", async () => {
          const channel = Math.max(1, Math.min(16, parseInt(body.querySelector<HTMLSelectElement>("#pcBindChan")?.value || "1", 10) || 1));
          const program = Math.max(0, Math.min(127, parseInt(body.querySelector<HTMLInputElement>("#pcBindNum")?.value || "0", 10) || 0));
          await apiPost("/api/midi/binding/add", {
            trigger: { kind: "program_change", channel, program },
            target: buildPcTarget(),
          });
          state = await getState();
          render();
        });

        body.querySelector("#pcBindLearnBtn")?.addEventListener("click", async () => {
          await apiPost("/api/midi/learn/start", { target: buildPcTarget() });
          state = await getState();
          showToast("MIDI Learn armed — send Program Change, CC, or Note from your controller…", true);
          render();
        });

        body.querySelector("#tapCcAddBtn")?.addEventListener("click", async () => {
          const channel = Math.max(1, Math.min(16, parseInt(body.querySelector<HTMLSelectElement>("#tapCcChan")?.value || "1", 10) || 1));
          const controller = Math.max(0, Math.min(127, parseInt(body.querySelector<HTMLInputElement>("#tapCcNum")?.value || "64", 10) || 0));
          await apiPost("/api/midi/binding/add", {
            trigger: { kind: "cc", channel, controller },
            target: { type: "tap_tempo" },
          });
          state = await getState();
          showToast(`Bound Ch ${channel} CC ${controller} → Tap Tempo`, true);
          render();
        });

        body.querySelector("#tapCcLearnBtn")?.addEventListener("click", async () => {
          await apiPost("/api/midi/learn/start", { target: { type: "tap_tempo" } });
          state = await getState();
          showToast("MIDI Learn armed — tap a MIDI CC footswitch to assign Tap Tempo…", true);
          render();
        });

        // MIDI controls
        body.querySelector("#midiPortSel")?.addEventListener("change", async (e) => {
          const val = (e.target as HTMLSelectElement).value;
          await apiPost("/api/midi/connect", { port: val });
          showToast(val ? `Connected MIDI: ${val}` : "MIDI disconnected", true);
          refreshMidiState();
        });

        body.querySelector("#cancelLearn")?.addEventListener("click", async () => {
          await apiPost("/api/midi/learn/cancel");
          refreshMidiState();
        });

        body.querySelectorAll<HTMLButtonElement>("[data-learn]").forEach((b) => {
          b.addEventListener("click", async () => {
            const target = JSON.parse(b.dataset.learn!);
            await apiPost("/api/midi/learn/start", { target });
            showToast("MIDI Learn armed — move pedal or press footswitch…", true);
            refreshMidiState();
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-del-midi]").forEach((b) => {
          b.addEventListener("click", async () => {
            await apiPost("/api/midi/binding/delete", { id: b.dataset.delMidi! });
            refreshMidiState();
          });
        });
        restoreScroll();
      };

      render();
    },
    true,
    "rigfoundry.modalSize.assign",
  );
}

// ---- 5. Folder-Tree & Configurable Library NAM / IR Capture Browser Modal ----
interface CapTreeNode {
  key: string;
  rootId: string;
  relDir: string;
  name: string;
  fullPath: string;
  removable: boolean;
  exists: boolean;
  count: number;
  children: Map<string, CapTreeNode>;
}

export async function openCaptureBrowserModal(slot: number, kind: CaptureKind, currentPath: string | null) {
  let allFiles: CaptureFileEntry[] = [];
  let roots: CaptureLibraryRoot[] = [];
  let defaultDir = "";
  let externalRefCount = 0;
  let legacyDirCount = 0;
  let activePath = currentPath || null;
  let selectedKey = "__all__";
  let filterTab: "all" | "favorites" | "recent" = "all";
  let query = "";
  let auditionMode = true;
  let showPathImport = false;
  let maxShown = 250;
  const expandedKeys = new Set<string>();

  const buildTree = (): CapTreeNode[] => {
    const rootNodes: CapTreeNode[] = [];
    const rootMap = new Map<string, CapTreeNode>();

    for (const r of roots) {
      const node: CapTreeNode = {
        key: `${r.id}::`,
        rootId: r.id,
        relDir: "",
        name: r.label,
        fullPath: r.path,
        removable: r.removable,
        exists: r.exists,
        count: 0,
        children: new Map(),
      };
      rootNodes.push(node);
      rootMap.set(r.id, node);
    }

    for (const f of allFiles) {
      const rid = f.root_id || "";
      let rNode = rootMap.get(rid);
      if (!rNode) {
        rNode = {
          key: `${rid}::`,
          rootId: rid,
          relDir: "",
          name: f.root_label || f.folder || "Library",
          fullPath: rid,
          removable: false,
          exists: true,
          count: 0,
          children: new Map(),
        };
        rootNodes.push(rNode);
        rootMap.set(rid, rNode);
      }
      rNode.count += 1;

      const rel = (f.rel_dir || "").trim();
      if (!rel) continue;
      const parts = rel.split("/").filter(Boolean);
      let cur = rNode;
      let acc = "";
      for (const part of parts) {
        acc = acc ? `${acc}/${part}` : part;
        let child = cur.children.get(part);
        if (!child) {
          child = {
            key: `${rid}::${acc}`,
            rootId: rid,
            relDir: acc,
            name: part,
            fullPath: `${rNode.fullPath}/${acc}`,
            removable: false,
            exists: true,
            count: 0,
            children: new Map(),
          };
          cur.children.set(part, child);
        }
        child.count += 1;
        cur = child;
      }
    }

    return rootNodes;
  };

  const loadLibrary = async (selectSubfolder?: string) => {
    try {
      const res = await getIrFiles(kind);
      allFiles =
        kind === "reverb"
          ? res.files || []
          : (res.files || []).filter((f) => f.kind === kind);
      roots = res.roots || [];
      defaultDir = res.dir || "";
      externalRefCount = res.external_ref_count || 0;
      legacyDirCount = res.legacy_dir_count || 0;
    } catch {
      allFiles = [];
      roots = [];
      externalRefCount = 0;
      legacyDirCount = 0;
    }

    // Auto-expand the local library root
    for (const r of roots) {
      expandedKeys.add(`${r.id}::`);
    }

    if (selectSubfolder && roots.length > 0) {
      const rId = roots[0].id;
      const cleanSub = selectSubfolder.replace(/^\/+|\/+$/g, "");
      if (cleanSub) {
        const parts = cleanSub.split("/").filter(Boolean);
        let acc = "";
        for (const part of parts) {
          acc = acc ? `${acc}/${part}` : part;
          expandedKeys.add(`${rId}::${acc}`);
        }
        selectedKey = `${rId}::${cleanSub}`;
      }
    } else if (activePath) {
      // Auto-expand the folder path containing the currently loaded file
      const activeFile = allFiles.find((f) => f.path === activePath);
      if (activeFile && activeFile.root_id) {
        expandedKeys.add(`${activeFile.root_id}::`);
        const parts = (activeFile.rel_dir || "").split("/").filter(Boolean);
        let acc = "";
        for (const part of parts) {
          acc = acc ? `${acc}/${part}` : part;
          expandedKeys.add(`${activeFile.root_id}::${acc}`);
        }
        selectedKey = `${activeFile.root_id}::${activeFile.rel_dir || ""}`;
      }
    }
  };

  await loadLibrary();

  const title =
    kind === "nam"
      ? "Neural Amp Modeler Library (.nam)"
      : kind === "reverb"
        ? "Space Convolution Reverb IR Library (.SDIR / .wav / .aif)"
        : "Cabinet Impulse Response Library (.wav)";
  const accent = kind === "nam" ? "#ef4444" : kind === "reverb" ? "#38bdf8" : "#f97316";
  const kindExtLabel = kind === "reverb" ? "reverb IR" : `.${kind}`;
  const uploadAccept = kind === "reverb" ? ".wav,.aif,.aiff,.sdir,.SDIR" : `.${kind}`;

  openModalShell(
    title,
    (body, close) => {
      let currentFiltered: CaptureFileEntry[] = [];

      const loadFile = async (entry: CaptureFileEntry, closeAfter: boolean) => {
        await apiPost("/api/chain/slot/file", { slot, path: entry.path });
        activePath = entry.path;
        // Optimistically update recent ranks so the Recent tab stays immediately accurate
        for (const f of allFiles) {
          if (f.path === entry.path) {
            f.recent_rank = 0;
          } else if (typeof f.recent_rank === "number") {
            f.recent_rank += 1;
          }
        }
        showToast(`Loaded ${entry.name}`, true);
        if (closeAfter) {
          close();
        } else {
          renderAll();
        }
      };

      const renderTreeNodesHtml = (nodes: CapTreeNode[], depth: number): string => {
        const sorted = [...nodes].sort((a, b) =>
          depth === 0 ? 0 : a.name.toLowerCase().localeCompare(b.name.toLowerCase()),
        );
        return sorted
          .map((n) => {
            const hasChildren = n.children.size > 0;
            const isExp = expandedKeys.has(n.key);
            const isSel = selectedKey === n.key;
            const indent = depth * 14;
            return `
              <div class="cap-tree-row ${isSel ? "active" : ""} ${!n.exists ? "missing" : ""}" style="padding-left:${8 + indent}px" data-tree-key="${escapeHtml(n.key)}" title="${escapeHtml(n.fullPath)}">
                <button type="button" class="cap-tree-exp ${hasChildren ? "" : "leaf"}" data-tree-exp="${escapeHtml(n.key)}" aria-label="Toggle folder">${hasChildren ? (isExp ? "▾" : "▸") : ""}</button>
                <span class="cap-tree-ico">${depth === 0 ? "🗂" : "📁"}</span>
                <span class="cap-tree-lbl">${escapeHtml(n.name)}</span>
                <span class="cap-tree-cnt">${n.count}</span>
                ${
                  n.removable
                    ? `<button type="button" class="cap-tree-del" data-rm-root="${escapeHtml(n.fullPath)}" title="Remove folder from library (files on disk are untouched)">×</button>`
                    : ""
                }
              </div>
              ${hasChildren && isExp ? renderTreeNodesHtml(Array.from(n.children.values()), depth + 1) : ""}
            `;
          })
          .join("");
      };

      const computeFiltered = (): CaptureFileEntry[] => {
        const q = query.trim().toLowerCase();
        const matches = allFiles.filter((f) => {
          if (filterTab === "favorites") {
            if (!f.favorite) return false;
          } else if (filterTab === "recent") {
            if (typeof f.recent_rank !== "number") return false;
          } else if (selectedKey !== "__all__") {
            const sep = selectedKey.indexOf("::");
            const selRoot = sep >= 0 ? selectedKey.slice(0, sep) : selectedKey;
            const selRel = sep >= 0 ? selectedKey.slice(sep + 2) : "";
            if ((f.root_id || "") !== selRoot) return false;
            if (selRel) {
              const fRel = f.rel_dir || "";
              if (fRel !== selRel && !fRel.startsWith(`${selRel}/`)) return false;
            }
          }
          if (!q) return true;
          return `${f.name} ${f.rel_dir || f.folder} ${f.root_label || ""}`.toLowerCase().includes(q);
        });
        if (filterTab === "recent") {
          matches.sort((a, b) => (a.recent_rank ?? 9999) - (b.recent_rank ?? 9999));
        } else {
          // Put favorites gently ahead when viewing All without breaking alphabetical order within each group?
          // Keep clean alphabetical order in folder browsing; favorites have their dedicated ★ tab.
        }
        return matches;
      };

      const breadcrumbText = (): string => {
        if (filterTab === "favorites") return "★ Favorite Captures";
        if (filterTab === "recent") return "Recent Captures (Newest First)";
        if (selectedKey === "__all__") return "All Library Folders";
        const sep = selectedKey.indexOf("::");
        const selRoot = sep >= 0 ? selectedKey.slice(0, sep) : selectedKey;
        const selRel = sep >= 0 ? selectedKey.slice(sep + 2) : "";
        const r = roots.find((x) => x.id === selRoot);
        const rName = r ? r.label : selRoot;
        if (!selRel) return rName;
        return `${rName} › ${selRel.split("/").join(" › ")}`;
      };

      const renderFilesOnly = () => {
        const listEl = body.querySelector<HTMLElement>("#capList");
        const countEl = body.querySelector<HTMLElement>("#capCount");
        const crumbEl = body.querySelector<HTMLElement>("#capCrumb");
        if (!listEl || !countEl || !crumbEl) return;

        currentFiltered = computeFiltered();
        crumbEl.textContent = breadcrumbText();

        if (currentFiltered.length === 0) {
          countEl.textContent =
            filterTab === "favorites"
              ? `No favorite .${kind} files yet — click the ★ star on any capture to save it here.`
              : filterTab === "recent"
                ? `No recently loaded .${kind} files yet.`
                : allFiles.length === 0
                  ? `No local .${kind} files yet. Click "⬆ Upload" or "📂 Import Folder…" to copy captures into ${defaultDir}.`
                  : `No matching .${kind} files in this folder.`;
          listEl.innerHTML = `<div class="empty-cta" style="padding:28px 12px">
            <div class="label-xs">${escapeHtml(countEl.textContent)}</div>
            ${selectedKey !== "__all__" && query ? `<button type="button" class="btn" id="capSearchAllBtn">Search Across All Folders</button>` : ""}
          </div>`;
          listEl.querySelector("#capSearchAllBtn")?.addEventListener("click", () => {
            filterTab = "all";
            selectedKey = "__all__";
            renderAll();
          });
          return;
        }

        const shown = currentFiltered.slice(0, maxShown);
        countEl.textContent =
          currentFiltered.length > shown.length
            ? `Showing ${shown.length} of ${currentFiltered.length} .${kind} files · ↑/↓ to audition`
            : `${currentFiltered.length} .${kind} file${currentFiltered.length === 1 ? "" : "s"} · ↑/↓ to audition · double-click to load & close`;

        listEl.innerHTML =
          shown
            .map((f, idx) => {
              const isLoaded = activePath === f.path;
              const isFav = !!f.favorite;
              const isRecent = typeof f.recent_rank === "number";
              const sub = f.rel_dir
                ? `${f.root_label || ""} / ${f.rel_dir}`
                : f.root_label || f.folder;
              const isLocalDeletable =
                f.path.startsWith("nam/") || f.path.startsWith("irs/") || f.path.startsWith("reverbs/");
              const badgeExt = (f.kind || kind).toUpperCase();
              return `<div class="cap-file-row ${isLoaded ? "loaded" : ""}" role="button" tabindex="0" data-cap-idx="${idx}" style="--cat:${accent}">
                <span class="cap-file-meta">
                  <span class="cap-file-name">${escapeHtml(f.name)}</span>
                  <span class="cap-file-sub">${escapeHtml(sub)}</span>
                </span>
                <span class="cap-file-acts">
                  ${isLoaded ? `<span class="pill builtin">Loaded</span>` : isRecent && filterTab === "recent" ? `<span class="pill recent">Recent</span>` : `<span class="pill">${escapeHtml(badgeExt)}</span>`}
                  <button type="button" class="fav-star ${isFav ? "on" : ""}" data-cap-fav="${idx}" title="${isFav ? "Remove from Favorites" : "Add to Favorites"}">${isFav ? "★" : "☆"}</button>
                  ${isLocalDeletable ? `<button type="button" class="btn danger" data-cap-del="${idx}" style="padding:2px 6px;font-size:11px" title="Delete from RigFoundry local library">🗑</button>` : ""}
                </span>
              </div>`;
            })
            .join("") +
          (currentFiltered.length > shown.length
            ? `<button type="button" class="btn" id="capShowMore" style="justify-content:center;margin-top:6px">Show More (${currentFiltered.length - shown.length} remaining)</button>`
            : "");

        listEl.querySelectorAll<HTMLElement>(".cap-file-row").forEach((row) => {
          const idx = parseInt(row.dataset.capIdx!, 10);
          const entry = currentFiltered[idx];
          if (!entry) return;
          row.addEventListener("click", async () => {
            await loadFile(entry, !auditionMode);
          });
          row.addEventListener("dblclick", async () => {
            await loadFile(entry, true);
          });
          row.addEventListener("keydown", async (ke) => {
            if (ke.key === "Enter" || ke.key === " ") {
              ke.preventDefault();
              await loadFile(entry, !auditionMode);
            }
          });
        });

        listEl.querySelectorAll<HTMLButtonElement>("[data-cap-fav]").forEach((star) => {
          star.addEventListener("click", async (e) => {
            e.stopPropagation();
            const idx = parseInt(star.dataset.capFav!, 10);
            const entry = currentFiltered[idx];
            if (!entry) return;
            const res = await toggleCaptureFavorite(entry.path);
            entry.favorite = res.favorite;
            renderAll();
          });
        });

        listEl.querySelectorAll<HTMLButtonElement>("[data-cap-del]").forEach((delBtn) => {
          delBtn.addEventListener("click", (e) => {
            e.stopPropagation();
            const idx = parseInt(delBtn.dataset.capDel!, 10);
            const entry = currentFiltered[idx];
            if (!entry) return;
            openConfirmModal(
              `Delete Local ${kind.toUpperCase()} File`,
              `Remove "${entry.name}.${kind}" from RigFoundry's local library?`,
              { confirmText: "Delete", danger: true },
              async () => {
                await deleteCaptureFile(entry.path);
                if (activePath === entry.path) activePath = null;
                showToast(`Deleted ${entry.name}.${kind}`, true);
                await loadLibrary();
                renderAll();
              },
            );
          });
        });

        listEl.querySelector("#capShowMore")?.addEventListener("click", () => {
          maxShown += 300;
          renderFilesOnly();
        });
      };

      const selectedSubfolder = (): string | undefined => {
        if (selectedKey === "__all__") return undefined;
        const sep = selectedKey.indexOf("::");
        const rel = sep >= 0 ? selectedKey.slice(sep + 2).trim() : "";
        return rel || undefined;
      };

      const renderAll = () => {
        const restoreScroll = beginModalRender(body);
        const treeNodes = buildTree();
        const favCount = allFiles.filter((f) => !!f.favorite).length;
        const recentCount = allFiles.filter((f) => typeof f.recent_rank === "number").length;
        const needsConsolidate = externalRefCount > 0 || legacyDirCount > 0;
        body.innerHTML = `
          <div style="display:flex;flex-direction:column;gap:10px;height:100%;min-height:0">
            <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap">
              <div class="seg" id="capTabs">
                <button type="button" data-cap-tab="all" class="${filterTab === "all" ? "active" : ""}">All (${allFiles.length})</button>
                <button type="button" data-cap-tab="favorites" class="${filterTab === "favorites" ? "active" : ""}">★ Favorites (${favCount})</button>
                <button type="button" data-cap-tab="recent" class="${filterTab === "recent" ? "active" : ""}">Recent (${recentCount})</button>
              </div>
              <input type="search" class="input-field" id="capQ" value="${escapeHtml(query)}" placeholder="Search ${allFiles.length} ${kindExtLabel} files…" style="flex:1;min-width:min(160px,100%)" />
              <button type="button" class="btn primary" id="capUploadBtn" title="Upload ${kindExtLabel} files directly into RigFoundry's local library (works on Mac, Linux &amp; iPad)">⬆ Upload…</button>
              <input type="file" id="capUploadInput" accept="${uploadAccept}" multiple hidden />
              <button type="button" class="btn" id="capImportDirBtn" title="Copy a folder of ${kindExtLabel} files (including subfolders) into RigFoundry's local library">📂 Import Folder…</button>
              <button type="button" class="btn ${showPathImport ? "active-pill" : ""}" id="capTogglePathBtn" title="Import a folder by typing or pasting its path (supports ~)">+ Path</button>
              <button type="button" class="btn ${needsConsolidate ? "warn-pill" : ""}" id="capConsolidateBtn" title="Copy any external/iCloud captures referenced by rigs or legacy folders into RigFoundry's local library and rewrite paths to portable relative form">📦 Consolidate${needsConsolidate ? ` (${externalRefCount + legacyDirCount})` : ""}</button>
              <button type="button" class="btn" id="capRefreshBtn" title="Rescan local library">↻</button>
              <button type="button" class="btn ${auditionMode ? "active-pill" : ""}" id="capAuditionBtn" title="Keep browser open when clicking captures so you can compare them while playing">${auditionMode ? "Audition: On" : "Audition: Off"}</button>
              ${activePath ? `<button type="button" class="btn danger" id="capClear">Clear</button>` : ""}
              <button type="button" class="btn" id="capDoneBtn">Done</button>
            </div>

            <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;padding:6px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px;font-size:11px;color:var(--muted)">
              <span>Local ${kind.toUpperCase()} Library: <code style="color:var(--text)">${escapeHtml(defaultDir)}</code></span>
              ${
                needsConsolidate
                  ? `<span style="color:var(--warn)">${externalRefCount > 0 ? `${externalRefCount} external rig reference${externalRefCount === 1 ? "" : "s"}` : ""}${externalRefCount > 0 && legacyDirCount > 0 ? " · " : ""}${legacyDirCount > 0 ? `${legacyDirCount} legacy external folder${legacyDirCount === 1 ? "" : "s"}` : ""} — click Consolidate to copy locally</span>`
                  : `<span style="color:var(--accent)">✓ All resources stored locally with portable paths</span>`
              }
            </div>

            ${
              showPathImport
                ? `<div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap;padding:8px 10px;background:var(--panel-2);border:1px solid var(--line);border-radius:8px">
                     <span class="label-xs">Import Folder into Local Library</span>
                     <input type="text" class="input-field" id="capAddPathInput" placeholder="~/Documents/${kind === "nam" ? "NAM Captures" : "Cabinet IRs"} or iCloud path…" style="flex:1;min-width:min(220px,100%);padding:5px 8px;font-size:12px" />
                     <button type="button" class="btn primary" id="capAddPathGo" style="padding:5px 10px;font-size:12px">Copy Into Local</button>
                   </div>`
                : ""
            }

            <div class="cap-browser">
              <aside class="cap-tree" id="capTree">
                <div class="cap-tree-head">
                  <span class="label-xs">Local Folders</span>
                </div>
                <div class="cap-tree-scroll">
                  <div class="cap-tree-row ${selectedKey === "__all__" ? "active" : ""}" data-tree-key="__all__">
                    <span class="cap-tree-exp leaf"></span>
                    <span class="cap-tree-ico">★</span>
                    <span class="cap-tree-lbl">All Local ${kind.toUpperCase()}s</span>
                    <span class="cap-tree-cnt">${allFiles.length}</span>
                  </div>
                  ${renderTreeNodesHtml(treeNodes, 0)}
                </div>
              </aside>

              <div class="cap-files-pane">
                <div class="cap-files-head">
                  <div class="cap-crumb" id="capCrumb"></div>
                  <div class="label-xs" id="capCount"></div>
                </div>
                <div class="cap-file-list" id="capList"></div>
              </div>
            </div>
          </div>
        `;

        body.querySelectorAll<HTMLButtonElement>("#capTabs button").forEach((btn) => {
          btn.addEventListener("click", () => {
            filterTab = btn.dataset.capTab as "all" | "favorites" | "recent";
            maxShown = 250;
            renderAll();
          });
        });

        const qEl = body.querySelector<HTMLInputElement>("#capQ")!;
        qEl.addEventListener("input", () => {
          query = qEl.value;
          maxShown = 250;
          renderFilesOnly();
        });

        // Keyboard ↑ / ↓ auditioning across visible list
        qEl.addEventListener("keydown", async (ke) => {
          if ((ke.key === "ArrowDown" || ke.key === "ArrowUp") && currentFiltered.length > 0) {
            ke.preventDefault();
            const curIdx = currentFiltered.findIndex((f) => f.path === activePath);
            const nextIdx =
              ke.key === "ArrowDown"
                ? (curIdx + 1) % currentFiltered.length
                : (curIdx <= 0 ? currentFiltered.length - 1 : curIdx - 1);
            const nextFile = currentFiltered[nextIdx];
            if (nextFile) {
              await loadFile(nextFile, false);
              body.querySelector<HTMLElement>(`[data-cap-idx="${nextIdx}"]`)?.scrollIntoView({ block: "nearest" });
            }
          }
        });

        const uploadInput = body.querySelector<HTMLInputElement>("#capUploadInput");
        body.querySelector("#capUploadBtn")?.addEventListener("click", () => uploadInput?.click());
        uploadInput?.addEventListener("change", async () => {
          const files = Array.from(uploadInput.files || []);
          if (files.length === 0) return;
          const sub = selectedSubfolder();
          let uploaded = 0;
          for (const f of files) {
            try {
              await uploadCaptureFile(kind, f, sub);
              uploaded += 1;
            } catch {
              // uploadCaptureFile already displays an error toast
            }
          }
          uploadInput.value = "";
          if (uploaded > 0) {
            showToast(`Uploaded ${uploaded} .${kind} file${uploaded === 1 ? "" : "s"} to local library`, true);
            await loadLibrary(sub);
            renderAll();
          }
        });

        body.querySelector("#capImportDirBtn")?.addEventListener("click", async () => {
          const btn = body.querySelector<HTMLButtonElement>("#capImportDirBtn")!;
          btn.disabled = true;
          try {
            const picked = await pickFolder(
              kind === "nam"
                ? "Choose a Folder of .nam Captures to Copy into RigFoundry"
                : "Choose a Folder of .wav IRs to Copy into RigFoundry",
            );
            if (picked.ok && picked.path) {
              const res = await importCaptureFolder(kind, picked.path);
              showToast(
                `Imported ${res.imported} .${kind} file${res.imported === 1 ? "" : "s"} into "${res.target_folder}"${res.skipped > 0 ? ` (${res.skipped} already local)` : ""}`,
                true,
              );
              await loadLibrary(res.target_folder);
              renderAll();
            } else if (picked.unsupported) {
              showPathImport = true;
              renderAll();
            }
          } finally {
            btn.disabled = false;
          }
        });

        body.querySelector("#capTogglePathBtn")?.addEventListener("click", () => {
          showPathImport = !showPathImport;
          renderAll();
          if (showPathImport) {
            body.querySelector<HTMLInputElement>("#capAddPathInput")?.focus();
          }
        });

        const submitManualPath = async () => {
          const inp = body.querySelector<HTMLInputElement>("#capAddPathInput");
          const raw = inp?.value.trim() || "";
          if (!raw) return;
          try {
            const res = await importCaptureFolder(kind, raw);
            showToast(
              `Imported ${res.imported} .${kind} file${res.imported === 1 ? "" : "s"} into "${res.target_folder}"${res.skipped > 0 ? ` (${res.skipped} already local)` : ""}`,
              true,
            );
            showPathImport = false;
            await loadLibrary(res.target_folder);
            renderAll();
          } catch {
            // apiPost already shows error toast
          }
        };
        body.querySelector("#capAddPathGo")?.addEventListener("click", submitManualPath);
        body.querySelector<HTMLInputElement>("#capAddPathInput")?.addEventListener("keydown", (ke) => {
          if (ke.key === "Enter") {
            ke.preventDefault();
            submitManualPath();
          }
        });

        body.querySelector("#capConsolidateBtn")?.addEventListener("click", () => {
          openConfirmModal(
            "Consolidate Captures into Local Library",
            `Copy all external/iCloud .nam & .wav captures referenced by your rigs, block presets${legacyDirCount > 0 ? `, and ${legacyDirCount} legacy external folder${legacyDirCount === 1 ? "" : "s"}` : ""} into RigFoundry's local library, and rewrite paths to portable relative paths? Original files are never deleted.`,
            { confirmText: "Consolidate Locally" },
            async () => {
              const res = await consolidateCaptureLibrary(true);
              const parts: string[] = [];
              if (res.files_copied > 0) parts.push(`${res.files_copied} copied`);
              if (res.rigs_updated > 0) parts.push(`${res.rigs_updated} rig${res.rigs_updated === 1 ? "" : "s"} updated`);
              if (res.presets_updated > 0) parts.push(`${res.presets_updated} preset${res.presets_updated === 1 ? "" : "s"} updated`);
              if (res.legacy_dirs_cleared > 0) parts.push(`${res.legacy_dirs_cleared} external dir${res.legacy_dirs_cleared === 1 ? "" : "s"} consolidated`);
              if (res.missing_files.length > 0) parts.push(`${res.missing_files.length} missing`);
              showToast(
                parts.length > 0
                  ? `Consolidated: ${parts.join(", ")}`
                  : "All captures and rigs are already local & portable",
                res.missing_files.length === 0,
              );
              await loadLibrary();
              renderAll();
            },
          );
        });

        body.querySelector("#capRefreshBtn")?.addEventListener("click", async () => {
          await loadLibrary();
          showToast(`Rescanned ${allFiles.length} .${kind} files`, true);
          renderAll();
        });

        body.querySelector("#capAuditionBtn")?.addEventListener("click", () => {
          auditionMode = !auditionMode;
          renderAll();
        });

        body.querySelector("#capClear")?.addEventListener("click", async () => {
          await apiPost("/api/chain/slot/file", { slot, path: "" });
          activePath = null;
          showToast("Cleared capture (using built-in model)", true);
          if (!auditionMode) close();
          else renderAll();
        });

        body.querySelector("#capDoneBtn")?.addEventListener("click", close);

        // Tree expand/collapse buttons
        body.querySelectorAll<HTMLButtonElement>("[data-tree-exp]").forEach((btn) => {
          btn.addEventListener("click", (e) => {
            e.stopPropagation();
            const k = btn.dataset.treeExp!;
            if (expandedKeys.has(k)) expandedKeys.delete(k);
            else expandedKeys.add(k);
            renderAll();
          });
        });

        // Tree folder selection
        body.querySelectorAll<HTMLElement>("[data-tree-key]").forEach((row) => {
          row.addEventListener("click", () => {
            const k = row.dataset.treeKey!;
            filterTab = "all";
            selectedKey = k;
            if (k !== "__all__") expandedKeys.add(k);
            maxShown = 250;
            renderAll();
          });
        });

        renderFilesOnly();
        restoreScroll();
      };

      renderAll();
      window.setTimeout(() => body.querySelector<HTMLInputElement>("#capQ")?.focus(), 30);
    },
    true,
    "rigfoundry.modal.captures",
  );
}

// ---- 6. 3-Column Setlist Manager Modal ----
export function openSetlistManagerModal(initialState: FullStateDto) {
  let setlists = JSON.parse(JSON.stringify(initialState.setlists)) as FullStateDto["setlists"];
  const rigs = initialState.rigs;
  let activeSetlistId = initialState.active_setlist_id;
  let selectedId: string | null =
    (activeSetlistId && setlists.some((s) => s.id === activeSetlistId) ? activeSetlistId : null) ??
    setlists[0]?.id ??
    null;
  let libQuery = "";

  openModalShell("Setlist Manager", (body) => {
    const getSelected = () => setlists.find((s) => s.id === selectedId) || null;

    const persist = async (sl: FullStateDto["setlists"][number]) => {
      const saved = await apiPost<FullStateDto["setlists"][number]>("/api/setlists/save", sl);
      const idx = setlists.findIndex((x) => x.id === sl.id || x.id === saved.id);
      if (idx >= 0) setlists[idx] = saved;
      else setlists.push(saved);
      selectedId = saved.id;
      render();
    };

    const render = () => {
      const restoreScroll = beginModalRender(body);
      const sel = getSelected();
      const q = libQuery.trim().toLowerCase();
      const filteredRigs = rigs.filter((r) => !q || r.name.toLowerCase().includes(q));

      body.innerHTML = `
        <div class="sl-grid">
          <div class="sl-col">
            <div class="sl-col-head">
              <span class="label-xs">Setlists (${setlists.length})</span>
              <button type="button" class="btn primary" id="slNew" style="padding:4px 9px;font-size:12px">+ New</button>
            </div>
            <div class="sl-list">
              ${
                setlists.length === 0
                  ? `<div class="label-xs" style="padding:10px">No setlists yet.</div>`
                  : setlists
                      .map(
                        (sl) => `<div class="sl-item ${sl.id === selectedId ? "active" : ""}" data-sl-pick="${sl.id}">
                          <div style="min-width:0;flex:1">
                            <div style="font-weight:600;font-size:13px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(sl.name)}</div>
                            <div style="font-size:11px;color:var(--muted)">${sl.rig_ids.length} rigs${sl.id === activeSetlistId ? " · Active" : ""}</div>
                          </div>
                        </div>`,
                      )
                      .join("")
              }
            </div>
            ${
              sel
                ? `<div style="display:flex;gap:6px;flex-wrap:wrap;padding-top:6px;border-top:1px solid var(--line)">
                    <button type="button" class="btn ${sel.id === activeSetlistId ? "primary" : ""}" id="slUse" style="padding:5px 8px;font-size:11px;flex:1;justify-content:center">${sel.id === activeSetlistId ? "Active Setlist" : "Load Setlist"}</button>
                    <button type="button" class="btn" id="slRename" style="padding:5px 8px;font-size:11px">Rename</button>
                    <button type="button" class="btn danger" id="slDelete" style="padding:5px 8px;font-size:11px">Delete</button>
                  </div>`
                : ""
            }
          </div>

          <div class="sl-col">
            <div class="sl-col-head">
              <span class="label-xs">${sel ? `${escapeHtml(sel.name)} (${sel.rig_ids.length})` : "Select a setlist"}</span>
            </div>
            <div class="sl-list">
              ${
                !sel
                  ? `<div class="label-xs" style="padding:10px">Create or pick a setlist on the left.</div>`
                  : sel.rig_ids.length === 0
                    ? `<div class="label-xs" style="padding:10px">Empty setlist — click + Add from the rig library →</div>`
                    : sel.rig_ids
                        .map((rid, idx) => {
                          const rig = rigs.find((r) => r.id === rid);
                          if (!rig) return "";
                          return `<div class="sl-item">
                            <span class="label-xs" style="width:18px;text-align:right">${idx + 1}</span>
                            <span class="color-dot" style="width:10px;height:10px;background:${escapeHtml(rig.color)};color:${escapeHtml(rig.color)};flex:none"></span>
                            <span style="flex:1;min-width:0;font-size:13px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(rig.name)}</span>
                            <button type="button" class="btn" data-up="${idx}" ${idx === 0 ? "disabled" : ""} style="padding:2px 6px;font-size:11px" title="Move up">↑</button>
                            <button type="button" class="btn" data-dn="${idx}" ${idx === sel.rig_ids.length - 1 ? "disabled" : ""} style="padding:2px 6px;font-size:11px" title="Move down">↓</button>
                            <button type="button" class="btn danger" data-rm="${idx}" style="padding:2px 6px;font-size:11px" title="Remove">×</button>
                          </div>`;
                        })
                        .join("")
              }
            </div>
          </div>

          <div class="sl-col">
            <div class="sl-col-head">
              <span class="label-xs">Rig Library (${rigs.length})</span>
            </div>
            <input type="search" class="input-field" id="slLibQ" value="${escapeHtml(libQuery)}" placeholder="Search rigs to add…" style="padding:5px 8px;font-size:12px" />
            <div class="sl-list">
              ${filteredRigs
                .map(
                  (r) => `<div class="sl-item">
                    <span class="color-dot" style="width:10px;height:10px;background:${escapeHtml(r.color)};color:${escapeHtml(r.color)};flex:none"></span>
                    <span style="flex:1;min-width:0;font-size:13px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${escapeHtml(r.name)}</span>
                    <button type="button" class="btn" data-add-rig="${r.id}" ${sel ? "" : "disabled"} style="padding:3px 8px;font-size:11px">+ Add</button>
                  </div>`,
                )
                .join("")}
            </div>
          </div>
        </div>
      `;

      body.querySelectorAll<HTMLElement>("[data-sl-pick]").forEach((row) => {
        row.addEventListener("click", () => {
          selectedId = row.dataset.slPick!;
          render();
        });
      });

      body.querySelector("#slNew")?.addEventListener("click", () => {
        openPromptModal(
          "New Setlist",
          { label: "Setlist name", defaultValue: "Live Set", confirmText: "Create" },
          async (name) => {
            await persist({ id: "", name, rig_ids: [] });
            showToast(`Created setlist "${name}"`, true);
          },
        );
      });

      body.querySelector("#slUse")?.addEventListener("click", async () => {
        if (!sel) return;
        activeSetlistId = sel.id;
        await apiPost("/api/setlists/select", { id: sel.id });
        showToast(`Loaded setlist "${sel.name}"`, true);
        render();
      });

      body.querySelector("#slRename")?.addEventListener("click", () => {
        if (!sel) return;
        openPromptModal(
          "Rename Setlist",
          { label: "Setlist name", defaultValue: sel.name, confirmText: "Rename" },
          async (name) => {
            sel.name = name;
            await persist(sel);
          },
        );
      });

      body.querySelector("#slDelete")?.addEventListener("click", () => {
        if (!sel) return;
        openConfirmModal(
          "Delete Setlist",
          `Delete setlist "${sel.name}"? (Your rigs will not be deleted.)`,
          { confirmText: "Delete", danger: true },
          async () => {
            await apiPost("/api/setlists/delete", { id: sel.id });
            setlists = setlists.filter((x) => x.id !== sel.id);
            if (activeSetlistId === sel.id) activeSetlistId = null;
            selectedId = setlists[0]?.id ?? null;
            render();
          },
        );
      });

      body.querySelectorAll<HTMLButtonElement>("[data-up]").forEach((b) => {
        b.addEventListener("click", () => {
          if (!sel) return;
          const idx = parseInt(b.dataset.up!, 10);
          if (idx > 0) {
            [sel.rig_ids[idx - 1], sel.rig_ids[idx]] = [sel.rig_ids[idx], sel.rig_ids[idx - 1]];
            persist(sel);
          }
        });
      });

      body.querySelectorAll<HTMLButtonElement>("[data-dn]").forEach((b) => {
        b.addEventListener("click", () => {
          if (!sel) return;
          const idx = parseInt(b.dataset.dn!, 10);
          if (idx + 1 < sel.rig_ids.length) {
            [sel.rig_ids[idx + 1], sel.rig_ids[idx]] = [sel.rig_ids[idx], sel.rig_ids[idx + 1]];
            persist(sel);
          }
        });
      });

      body.querySelectorAll<HTMLButtonElement>("[data-rm]").forEach((b) => {
        b.addEventListener("click", () => {
          if (!sel) return;
          const idx = parseInt(b.dataset.rm!, 10);
          sel.rig_ids.splice(idx, 1);
          persist(sel);
        });
      });

      body.querySelectorAll<HTMLButtonElement>("[data-add-rig]").forEach((b) => {
        b.addEventListener("click", () => {
          if (!sel) return;
          sel.rig_ids.push(b.dataset.addRig!);
          persist(sel);
        });
      });

      const qInput = body.querySelector<HTMLInputElement>("#slLibQ");
      qInput?.addEventListener("input", () => {
        libQuery = qInput.value;
        render();
        const nextQ = body.querySelector<HTMLInputElement>("#slLibQ");
        if (nextQ) {
          nextQ.focus({ preventScroll: true });
          nextQ.setSelectionRange(nextQ.value.length, nextQ.value.length);
        }
      });
      restoreScroll();
    };

    render();
  });
}

/**
 * Custom Dry DI .wav Loop Picker / Uploader for Test Guitar auditioning.
 */
export function openDiWavModal(state: FullStateDto) {
  openModalShell(
    "Recorded & Local Dry DI Loops (.wav)",
    (body, close) => {
      let files: DiFileEntry[] = [];
      let diDir = "";
      let query = "";
      let loading = true;
      let activePath = state.test_wav_path;
      let activeName = state.test_wav_name;
      let rigDefaultDi = state.rig.default_di_wav || null;

      const isRigDefault = (filePath: string) => {
        if (!rigDefaultDi) return false;
        const a = rigDefaultDi.replace(/\\/g, "/");
        const b = filePath.replace(/\\/g, "/");
        return a === b || (a.startsWith("di/") && b.endsWith("/" + a));
      };
      const defaultDiDisplayName = () => {
        if (!rigDefaultDi) return "";
        const norm = rigDefaultDi.replace(/\\/g, "/");
        const base = norm.split("/").pop() || norm;
        return base.replace(/\.wav$/i, "");
      };

      const reloadFiles = () => {
        getDiFiles()
          .then((res) => {
            files = res.files || [];
            diDir = res.dir || "";
            loading = false;
            render();
          })
          .catch(() => {
            loading = false;
            render();
          });
      };

      const render = () => {
        const restoreScroll = beginModalRender(body);
        const q = query.trim().toLowerCase();
        const filtered = files.filter(
          (f) => !q || f.name.toLowerCase().includes(q) || f.folder.toLowerCase().includes(q),
        );

        body.innerHTML = `
          <div style="display:flex;flex-direction:column;gap:12px">
            <div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;padding:12px;border-radius:10px;background:var(--panel-2);border:1px solid var(--line)">
              <div style="min-width:0;flex:1">
                <div style="font-size:13px;font-weight:600">Pick or rename any recorded dry guitar DI .wav loop</div>
                <div style="font-size:11px;color:var(--muted);margin-top:2px">
                  Supports 16/24/32-bit PCM &amp; 32-bit float mono/stereo WAV at any sample rate. Loops seamlessly through your rig.
                </div>
                ${activeName ? `<div style="font-size:11px;color:var(--accent);margin-top:4px">Currently loaded: <b>${escapeHtml(activeName)}</b></div>` : ""}
                <div style="font-size:11px;color:var(--muted);margin-top:4px;display:flex;align-items:center;gap:6px;flex-wrap:wrap">
                  <span>Default for <b>${escapeHtml(state.rig.name)}</b>: ${rigDefaultDi ? `<b style="color:var(--accent)">★ ${escapeHtml(defaultDiDisplayName())}</b>` : "None"}</span>
                  ${rigDefaultDi ? `<button type="button" class="btn" id="diClearRigDefaultBtn" style="padding:2px 7px;font-size:10px">Clear</button>` : ""}
                </div>
              </div>
              <label class="btn primary" style="cursor:pointer;flex:none">
                Import .wav File…
                <input type="file" id="diWavFileInput" accept=".wav,audio/wav" hidden />
              </label>
            </div>

            <div style="display:flex;gap:8px;align-items:center">
              <input type="text" class="input-field" id="diSearchInput" placeholder="Filter recorded / local DI .wav files…" value="${escapeHtml(query)}" style="flex:1" />
              <button type="button" class="btn" id="diPathBtn">Load by Path…</button>
            </div>

            ${diDir ? `<div style="font-size:11px;color:var(--muted)">Saved DI library folder: <code>${escapeHtml(diDir)}</code></div>` : ""}

            <div style="display:flex;flex-direction:column;gap:6px;max-height:340px;overflow-y:auto">
              ${
                loading
                  ? `<div style="font-size:12px;color:var(--muted);padding:12px">Scanning local DI folders…</div>`
                  : filtered.length === 0
                    ? `<div style="font-size:12px;color:var(--muted);padding:12px">No .wav files found in your DI folders yet. Click <b>● Rec DI</b> in the toolbar to record a riff, or <b>Import .wav File…</b> above.</div>`
                    : filtered
                        .map(
                          (f) => `
                            <div class="rig-row ${activePath === f.path ? "current" : ""}" style="width:100%;display:flex;align-items:center;gap:8px">
                              <button type="button" data-di-path="${escapeHtml(f.path)}" style="flex:1;min-width:0;display:flex;align-items:center;gap:8px;background:none;border:none;color:inherit;text-align:left;cursor:pointer;padding:0;font:inherit">
                                <span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-weight:600">${escapeHtml(f.name)}</span>
                                <span class="pill">${escapeHtml(f.folder)}</span>
                              </button>
                              <button type="button" class="btn ${isRigDefault(f.path) ? "primary" : ""}" data-di-default="${escapeHtml(f.path)}" title="${isRigDefault(f.path) ? "Clear as default DI for this rig" : "Set as default DI for this rig"}" style="padding:4px 8px;font-size:12px;flex:none">${isRigDefault(f.path) ? "★" : "☆"}</button>
                              <button type="button" class="btn" data-di-rename="${escapeHtml(f.path)}" data-di-name="${escapeHtml(f.name)}" title="Rename DI loop" style="padding:4px 8px;font-size:12px;flex:none">✎</button>
                              ${
                                f.deletable
                                  ? `<button type="button" class="btn danger" data-di-delete="${escapeHtml(f.path)}" data-di-name="${escapeHtml(f.name)}" title="Delete recorded DI loop" style="padding:4px 8px;font-size:12px;flex:none">🗑</button>`
                                  : ""
                              }
                            </div>
                          `,
                        )
                        .join("")
              }
            </div>
          </div>
        `;

        const fileInput = body.querySelector<HTMLInputElement>("#diWavFileInput");
        fileInput?.addEventListener("change", async () => {
          const file = fileInput.files?.[0];
          if (!file) return;
          try {
            showToast(`Loading ${file.name}…`, true);
            await uploadTestWav(file, true);
            close();
          } catch {
            // toast shown by uploadTestWav
          }
        });

        const searchEl = body.querySelector<HTMLInputElement>("#diSearchInput");
        searchEl?.addEventListener("input", () => {
          query = searchEl.value;
          render();
          const next = body.querySelector<HTMLInputElement>("#diSearchInput");
          if (next) {
            next.focus({ preventScroll: true });
            next.setSelectionRange(next.value.length, next.value.length);
          }
        });

        body.querySelector("#diPathBtn")?.addEventListener("click", () => {
          openPromptModal(
            "Load Dry DI .wav by Path",
            {
              label: "Absolute path to a local .wav file",
              defaultValue: activePath || "",
              placeholder: "/Users/.../my-guitar-di.wav",
              confirmText: "Load & Play",
            },
            async (p) => {
              await apiPost("/api/audio/test-tone", { wav_path: p, active: true });
              close();
            },
          );
        });

        body.querySelectorAll<HTMLButtonElement>("[data-di-path]").forEach((btn) => {
          btn.addEventListener("click", async () => {
            try {
              await apiPost("/api/audio/test-tone", { wav_path: btn.dataset.diPath!, active: true });
              close();
            } catch {
              // toast shown by apiPost
            }
          });
        });

        body.querySelector("#diClearRigDefaultBtn")?.addEventListener("click", async () => {
          try {
            await apiPost("/api/rigs/default-di", { default_di_wav: null });
            rigDefaultDi = null;
            render();
          } catch {
            // toast shown by apiPost
          }
        });

        body.querySelectorAll<HTMLButtonElement>("[data-di-default]").forEach((btn) => {
          btn.addEventListener("click", async (e) => {
            e.stopPropagation();
            const targetPath = btn.dataset.diDefault!;
            const nextVal = isRigDefault(targetPath) ? null : targetPath;
            try {
              const res = await apiPost<{ ok: boolean; default_di_wav: string | null }>("/api/rigs/default-di", {
                default_di_wav: nextVal,
              });
              rigDefaultDi = res.default_di_wav;
              if (nextVal) {
                activePath = targetPath;
                const match = files.find((f) => f.path === targetPath);
                if (match) activeName = match.name;
              }
              render();
            } catch {
              // toast shown by apiPost
            }
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-di-rename]").forEach((btn) => {
          btn.addEventListener("click", (e) => {
            e.stopPropagation();
            const oldPath = btn.dataset.diRename!;
            const oldName = btn.dataset.diName || "";
            openPromptModal(
              "Rename DI Loop",
              {
                label: "Give this recorded DI loop a memorable name",
                defaultValue: oldName,
                placeholder: "e.g. Clean Strat Chords 110bpm",
                confirmText: "Rename",
              },
              async (nextName) => {
                const res = await renameDiFile(oldPath, nextName);
                if (activePath === oldPath) {
                  activePath = res.path;
                  activeName = res.name;
                }
                reloadFiles();
              },
            );
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-di-delete]").forEach((btn) => {
          btn.addEventListener("click", (e) => {
            e.stopPropagation();
            const delPath = btn.dataset.diDelete!;
            const delName = btn.dataset.diName || "DI Loop";
            openConfirmModal(
              "Delete DI Loop",
              `Permanently delete "${delName}.wav" from your RigFoundry DI folder?`,
              { confirmText: "Delete", danger: true },
              async () => {
                await deleteDiFile(delPath);
                if (activePath === delPath) {
                  try {
                    const fresh = await getState();
                    activePath = fresh.test_wav_path;
                    activeName = fresh.test_wav_name;
                  } catch {
                    activePath = null;
                    activeName = null;
                  }
                }
                reloadFiles();
              },
            );
          });
        });
        restoreScroll();
      };

      render();
      reloadFiles();
    },
    false,
  );
}

function formatChoiceSpec(ov?: ParamOverride, fallbackStrings?: string[], fallbackNorms?: number[]): string {
  const strings = ov?.value_strings?.length ? ov.value_strings : fallbackStrings || [];
  const norms = ov?.value_norms?.length === strings.length
    ? ov.value_norms
    : fallbackNorms?.length === strings.length
      ? fallbackNorms
      : [];
  if (strings.length === 0) return "";
  const isEven =
    norms.length === 0 ||
    norms.every((v, i) => Math.abs(v - (strings.length > 1 ? i / (strings.length - 1) : 0)) < 1e-3);
  if (isEven) return strings.join(", ");
  return strings.map((s, i) => `${s}=${Number(norms[i].toFixed(4))}`).join(", ");
}

function parseNormExpr(tok: string): number | null {
  const t = tok.trim();
  if (!t) return null;
  if (t.includes("/")) {
    const [a, b] = t.split("/", 2).map((x) => parseFloat(x.trim()));
    if (Number.isFinite(a) && Number.isFinite(b) && Math.abs(b) > 1e-9) {
      return Math.max(0, Math.min(1, a / b));
    }
    return null;
  }
  const v = parseFloat(t);
  return Number.isFinite(v) ? Math.max(0, Math.min(1, v)) : null;
}

function parseChoiceSpec(raw: string): { value_strings: string[]; value_norms: number[] } {
  const parts = raw
    .split(",")
    .map((p) => p.trim())
    .filter(Boolean);
  const strings: string[] = [];
  const norms: number[] = [];
  let allHaveNorm = parts.length > 0;
  for (const part of parts) {
    const eq = part.lastIndexOf("=");
    if (eq > 0) {
      const lbl = part.slice(0, eq).trim();
      const val = parseNormExpr(part.slice(eq + 1));
      if (lbl && val !== null) {
        strings.push(lbl);
        norms.push(val);
        continue;
      }
    }
    strings.push(part);
    allHaveNorm = false;
  }
  return { value_strings: strings, value_norms: allHaveNorm ? norms : [] };
}

// ---- 8. Bulk Plugin Knob & Parameter Type Mapping Editor Modal ----
export function openKnobMapModal(
  slot: number,
  block: SlotBlock,
  params: ParameterDescriptor[],
  onDone?: () => void,
  globalOverrides?: Record<string, ParamOverride>,
) {
  const draftLabels: Record<number, string> = {};
  for (const [k, v] of Object.entries(block.param_labels || {})) {
    if (v.trim()) draftLabels[parseInt(k, 10)] = v;
  }

  const slotOvs = block.param_overrides || {};
  const globOvs = globalOverrides || {};
  const hasSlotOvs = Object.keys(slotOvs).length > 0;
  const hasGlobOvs = Object.keys(globOvs).length > 0;
  let saveForPlugin = hasGlobOvs && !hasSlotOvs;

  const draftKind: Record<number, "" | "continuous" | "toggle" | "choice"> = {};
  const draftSpec: Record<number, string> = {};
  for (const p of params) {
    const ov = slotOvs[String(p.index)] || globOvs[String(p.index)];
    if (ov && ov.kind) {
      draftKind[p.index] = ov.kind;
      draftSpec[p.index] = formatChoiceSpec(ov);
    } else {
      draftKind[p.index] = "";
      draftSpec[p.index] = formatChoiceSpec(undefined, p.value_strings, p.value_norms);
    }
  }

  const draftPinned = new Set<number>(block.pinned_params || []);
  const macroRe = /\b(knob|switch|macro|assign|ctrl|control|button|pedal|exp|footswitch|slider)\b/i;
  const macroCount = params.filter((p) => macroRe.test(p.name)).length;

  let query = "";
  let tab: "all" | "pinned" | "renamed" | "macros" =
    params.length > 20 && macroCount >= 4 ? "macros" : "all";

  openModalShell(
    `Map Parameters & Types · ${slotDisplayName(block)}`,
    (body, close) => {
      const render = () => {
        const restoreScroll = beginModalRender(body);
        const customCount = params.filter(
          (p) => !!(draftLabels[p.index] || "").trim() || !!(draftKind[p.index] || ""),
        ).length;
        const q = query.trim().toLowerCase();
        const filtered = params.filter((p) => {
          if (tab === "pinned" && !draftPinned.has(p.index)) return false;
          if (tab === "renamed" && !(draftLabels[p.index] || "").trim() && !draftKind[p.index]) return false;
          if (tab === "macros" && !macroRe.test(p.name)) return false;
          if (!q) return true;
          const custom = (draftLabels[p.index] || "").toLowerCase();
          return (
            p.name.toLowerCase().includes(q) ||
            custom.includes(q) ||
            String(p.index + 1) === q
          );
        });

        body.innerHTML = `
          <div style="display:flex;flex-direction:column;gap:10px;height:100%;min-height:0">
            <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
              <input type="search" class="input-field" id="kmSearch" value="${escapeHtml(query)}" placeholder="Search ${params.length} parameters or custom names…" style="flex:1;min-width:min(180px,100%)" />
              <div class="seg" id="kmTabs">
                <button type="button" data-tab="all" class="${tab === "all" ? "active" : ""}">All (${params.length})</button>
                ${macroCount > 0 ? `<button type="button" data-tab="macros" class="${tab === "macros" ? "active" : ""}">Macros (${macroCount})</button>` : ""}
                <button type="button" data-tab="pinned" class="${tab === "pinned" ? "active" : ""}">★ Pinned (${draftPinned.size})</button>
                <button type="button" data-tab="renamed" class="${tab === "renamed" ? "active" : ""}">Custom (${customCount})</button>
              </div>
            </div>

            <div class="label-xs" style="opacity:.8">
              Rename knobs, pin favorites, or override control types (<strong>Knob</strong>, <strong>Toggle</strong>, or <strong>Choice</strong> dropdown). For Choice lists, enter comma-separated names (optionally <code>Name=0.25</code> or <code>Name=1/24</code> for exact steps).
            </div>

            <div class="knob-map-list" id="kmList">
              ${
                filtered.length === 0
                  ? `<div class="label-xs" style="padding:18px;text-align:center">No parameters match this filter.</div>`
                  : filtered
                      .map((p) => {
                        const custom = draftLabels[p.index] || "";
                        const pinned = draftPinned.has(p.index);
                        const kOv = draftKind[p.index] || "";
                        const spec = draftSpec[p.index] || "";
                        const autoLbl =
                          p.kind === "toggle" || p.is_toggle
                            ? "Auto (Toggle)"
                            : p.kind === "choice"
                              ? `Auto (Choice · ${p.value_strings?.length || 0})`
                              : "Auto (Knob)";
                        const hasCustom = !!custom || !!kOv;
                        const showOpts = kOv === "toggle" || kOv === "choice";
                        return `
                          <div class="knob-map-row ${hasCustom ? "renamed" : ""}" data-km-idx="${p.index}">
                            <button type="button" class="mini-act ${pinned ? "pinned" : ""}" data-km-pin="${p.index}" title="${pinned ? "Unpin" : "Pin to top"}">★</button>
                            <span class="km-idx">#${p.index + 1}</span>
                            <span class="km-orig" title="${escapeHtml(p.name)}">${escapeHtml(p.name)}</span>
                            <input type="text" class="input-field km-input" data-km-input="${p.index}" maxlength="48"
                              value="${escapeHtml(custom)}" placeholder="${escapeHtml(p.name)}" />
                            <select class="select-field km-type" data-km-type="${p.index}" title="Control type override">
                              <option value="" ${kOv === "" ? "selected" : ""}>${autoLbl}</option>
                              <option value="continuous" ${kOv === "continuous" ? "selected" : ""}>Knob</option>
                              <option value="toggle" ${kOv === "toggle" ? "selected" : ""}>Toggle</option>
                              <option value="choice" ${kOv === "choice" ? "selected" : ""}>Choice</option>
                            </select>
                            <button type="button" class="btn km-clear-row" data-km-clear="${p.index}" ${hasCustom ? "" : "disabled"} title="Reset name & type to Auto">✕</button>
                            ${
                              showOpts
                                ? `<div class="km-opts-row">
                                     <span class="label-xs">${kOv === "toggle" ? "Labels" : "Options"}</span>
                                     <input type="text" class="input-field km-opts-input" data-km-opts="${p.index}"
                                       value="${escapeHtml(spec)}"
                                       placeholder="${kOv === "toggle" ? "Off, On" : "e.g. Clean, Crunch, Lead  (or  Msec=0.25, Note=0.5, Dotted=0.75, Triplet=1)"}" />
                                   </div>`
                                : ""
                            }
                          </div>
                        `;
                      })
                      .join("")
              }
            </div>

            <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap;padding-top:6px;border-top:1px solid var(--line)">
              <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;color:var(--muted);cursor:pointer">
                <input type="checkbox" id="kmSaveGlobal" ${saveForPlugin ? "checked" : ""} />
                Save type overrides for all rigs using <strong>${escapeHtml(block.name)}</strong>
              </label>
              <div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center">
                <button type="button" class="btn danger" id="kmClearAll" ${customCount === 0 ? "disabled" : ""}>Reset All (${customCount})</button>
                <button type="button" class="btn" id="kmCancel">Cancel</button>
                <button type="button" class="btn primary" id="kmSave">Save Mapping</button>
              </div>
            </div>
          </div>
        `;

        const searchEl = body.querySelector<HTMLInputElement>("#kmSearch");
        searchEl?.addEventListener("input", () => {
          query = searchEl.value;
          render();
          const next = body.querySelector<HTMLInputElement>("#kmSearch");
          if (next) {
            next.focus({ preventScroll: true });
            next.setSelectionRange(next.value.length, next.value.length);
          }
        });

        body.querySelectorAll<HTMLButtonElement>("#kmTabs button").forEach((btn) => {
          btn.addEventListener("click", () => {
            tab = btn.dataset.tab as typeof tab;
            render();
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-km-pin]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const idx = parseInt(btn.dataset.kmPin!, 10);
            if (draftPinned.has(idx)) draftPinned.delete(idx);
            else draftPinned.add(idx);
            btn.classList.toggle("pinned", draftPinned.has(idx));
            const pinnedTab = body.querySelector<HTMLButtonElement>('#kmTabs [data-tab="pinned"]');
            if (pinnedTab) pinnedTab.textContent = `★ Pinned (${draftPinned.size})`;
          });
        });

        const inputs = Array.from(body.querySelectorAll<HTMLInputElement>("[data-km-input]"));
        const refreshCounts = () => {
          const count = params.filter(
            (p) => !!(draftLabels[p.index] || "").trim() || !!(draftKind[p.index] || ""),
          ).length;
          const renTab = body.querySelector<HTMLButtonElement>('#kmTabs [data-tab="renamed"]');
          if (renTab) renTab.textContent = `Custom (${count})`;
          const clrAll = body.querySelector<HTMLButtonElement>("#kmClearAll");
          if (clrAll) {
            clrAll.disabled = count === 0;
            clrAll.textContent = `Reset All (${count})`;
          }
        };

        inputs.forEach((inp, rowPos) => {
          const idx = parseInt(inp.dataset.kmInput!, 10);
          inp.addEventListener("input", () => {
            const v = inp.value;
            if (v.trim()) draftLabels[idx] = v;
            else delete draftLabels[idx];
            const hasCustom = !!v.trim() || !!(draftKind[idx] || "");
            const row = inp.closest(".knob-map-row");
            row?.classList.toggle("renamed", hasCustom);
            const clrBtn = row?.querySelector<HTMLButtonElement>("[data-km-clear]");
            if (clrBtn) clrBtn.disabled = !hasCustom;
            refreshCounts();
          });
          inp.addEventListener("keydown", (ke) => {
            if (ke.key === "Enter") {
              ke.preventDefault();
              const nextInp = inputs[rowPos + 1];
              if (nextInp) {
                nextInp.focus({ preventScroll: true });
                nextInp.select();
              } else {
                body.querySelector<HTMLButtonElement>("#kmSave")?.click();
              }
            }
          });
        });

        body.querySelectorAll<HTMLSelectElement>("[data-km-type]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const idx = parseInt(sel.dataset.kmType!, 10);
            draftKind[idx] = sel.value as "" | "continuous" | "toggle" | "choice";
            render();
          });
        });

        body.querySelectorAll<HTMLInputElement>("[data-km-opts]").forEach((inp) => {
          const idx = parseInt(inp.dataset.kmOpts!, 10);
          inp.addEventListener("input", () => {
            draftSpec[idx] = inp.value;
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-km-clear]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const idx = parseInt(btn.dataset.kmClear!, 10);
            delete draftLabels[idx];
            draftKind[idx] = "";
            render();
          });
        });

        body.querySelector<HTMLInputElement>("#kmSaveGlobal")?.addEventListener("change", (e) => {
          saveForPlugin = (e.target as HTMLInputElement).checked;
        });

        body.querySelector("#kmClearAll")?.addEventListener("click", () => {
          for (const k of Object.keys(draftLabels)) delete draftLabels[Number(k)];
          for (const p of params) draftKind[p.index] = "";
          render();
        });

        body.querySelector("#kmCancel")?.addEventListener("click", close);

        body.querySelector("#kmSave")?.addEventListener("click", async () => {
          const cleanLabels: Record<string, string> = {};
          for (const [k, v] of Object.entries(draftLabels)) {
            const t = v.trim();
            if (t) cleanLabels[k] = t;
          }
          const cleanOverrides: Record<string, ParamOverride> = {};
          for (const p of params) {
            const k = draftKind[p.index];
            if (!k) continue;
            if (k === "continuous") {
              cleanOverrides[String(p.index)] = { kind: "continuous" };
            } else if (k === "toggle") {
              const parsed = parseChoiceSpec(draftSpec[p.index] || "");
              cleanOverrides[String(p.index)] = {
                kind: "toggle",
                value_strings: parsed.value_strings.length === 2 ? parsed.value_strings : ["Off", "On"],
                value_norms: parsed.value_norms.length === 2 ? parsed.value_norms : [],
              };
            } else if (k === "choice") {
              const parsed = parseChoiceSpec(draftSpec[p.index] || "");
              if (parsed.value_strings.length < 2) {
                showToast(`Choice parameter "${p.name}" needs at least 2 comma-separated options`, false);
                return;
              }
              cleanOverrides[String(p.index)] = {
                kind: "choice",
                value_strings: parsed.value_strings,
                value_norms: parsed.value_norms,
              };
            }
          }
          await apiPost("/api/chain/slot/param-labels", {
            slot,
            param_labels: cleanLabels,
            pinned_params: Array.from(draftPinned),
            param_overrides: cleanOverrides,
            save_for_plugin: saveForPlugin,
          });
          showToast(`Saved parameter mapping for ${block.name}`, true);
          close();
          onDone?.();
        });
        restoreScroll();
      };

      render();
    },
    true,
    "rigfoundry.modalSize.knobMap",
  );
}

export function openBlockPresetsModal(opts: {
  slot: number;
  block: SlotBlock | null;
  canAddSlot: boolean;
  presets: BlockPresetSummary[];
  onApplied?: (res: { slot: number; name: string; mode: string }) => void;
  onChanged?: () => void;
}) {
  const isRouting =
    !!opts.block &&
    (opts.block.plugin_uid === "builtin:split" || opts.block.plugin_uid === "builtin:mix");
  const canSaveCurrent = !!opts.block && !isRouting;
  const targetUid = opts.block && !isRouting ? opts.block.plugin_uid : null;

  let presets: BlockPresetSummary[] = [...opts.presets];
  let query = "";
  let scope: "matching" | "all" =
    targetUid && presets.some((p) => p.plugin_uid === targetUid) ? "matching" : "all";

  openModalShell(
    opts.block ? `Block Presets — Slot ${opts.slot + 1} (${slotDisplayName(opts.block)})` : `Block Presets — Slot ${opts.slot + 1}`,
    (body, close) => {
      const reloadFromServer = async () => {
        try {
          const res = await getState();
          presets = [...(res.block_presets || [])];
        } catch {
          // keep current list on transient error
        }
        opts.onChanged?.();
        render();
      };

      const render = () => {
        const restoreScroll = beginModalRender(body);
        const matchingCount = targetUid ? presets.filter((p) => p.plugin_uid === targetUid).length : 0;
        if (scope === "matching" && matchingCount === 0) scope = "all";

        const q = query.trim().toLowerCase();
        const filtered = presets.filter((p) => {
          if (scope === "matching" && targetUid && p.plugin_uid !== targetUid) return false;
          if (!q) return true;
          return (
            p.name.toLowerCase().includes(q) ||
            p.plugin_name.toLowerCase().includes(q) ||
            (CATEGORY_LABEL[p.category] || "").toLowerCase().includes(q)
          );
        });

        body.innerHTML = `
          <div class="bp-toolbar">
            <input type="search" class="input-field" id="bpSearch" placeholder="Search saved block presets…" value="${escapeHtml(query)}" autocomplete="off" style="flex:1;min-width:160px" />
            ${
              targetUid
                ? `<div class="seg" id="bpScopeSeg">
                    <button type="button" data-scope="matching" class="${scope === "matching" ? "active" : ""}">This Plugin (${matchingCount})</button>
                    <button type="button" data-scope="all" class="${scope === "all" ? "active" : ""}">All (${presets.length})</button>
                  </div>`
                : ""
            }
            ${
              canSaveCurrent
                ? `<button type="button" class="btn primary" id="bpSaveCurrentBtn" title="Save Slot ${opts.slot + 1} (${escapeHtml(opts.block!.name)}) as a reusable preset">★ Save Current…</button>`
                : ""
            }
          </div>
          <div class="bp-list picker-list">
            ${
              filtered.length === 0
                ? `<div class="bp-empty">
                    ${
                      presets.length === 0
                        ? `No saved block presets yet.${canSaveCurrent ? ` Click <strong>★ Save Current…</strong> to save your dialed-in ${escapeHtml(opts.block!.name)} settings for any rig.` : " Right-click any pedal or amp block to save its settings as a preset."}`
                        : "No presets match your filter."
                    }
                  </div>`
                : filtered
                    .map((p) => {
                      const samePlugin = !!targetUid && p.plugin_uid === targetUid;
                      const dotColor = blockAccentColor(p.plugin_uid, p.category);
                      const fmt = p.format === "builtin" ? "DSP" : p.format.toUpperCase();
                      return `
                        <div class="bp-row ${samePlugin ? "same-plugin" : ""}" data-pid="${escapeHtml(p.id)}">
                          <span class="bp-dot" style="background:${dotColor}"></span>
                          <div class="bp-meta">
                            <div class="bp-name">${escapeHtml(p.name)}</div>
                            <div class="bp-sub">${escapeHtml(p.plugin_name)} · ${CATEGORY_LABEL[p.category]} · <span class="pill ${p.format}">${fmt}</span></div>
                          </div>
                          <div class="bp-acts">
                            <button type="button" class="btn primary" data-act="apply" title="${samePlugin ? "Apply settings in-place (instant, no reload)" : `Load ${escapeHtml(p.plugin_name)} with this preset into Slot ${opts.slot + 1}`}">${samePlugin ? "Apply" : "Load"}</button>
                            ${
                              opts.block && opts.canAddSlot
                                ? `<button type="button" class="btn" data-act="insert" title="Insert this preset into a new slot after Slot ${opts.slot + 1}">+ After</button>`
                                : ""
                            }
                            <button type="button" class="btn" data-act="rename" title="Rename preset">✎</button>
                            <button type="button" class="btn danger" data-act="delete" title="Delete preset">🗑</button>
                          </div>
                        </div>
                      `;
                    })
                    .join("")
            }
          </div>
        `;

        const searchEl = body.querySelector<HTMLInputElement>("#bpSearch");
        searchEl?.addEventListener("input", () => {
          query = searchEl.value;
          const pos = searchEl.selectionStart ?? query.length;
          render();
          const nextEl = body.querySelector<HTMLInputElement>("#bpSearch");
          if (nextEl) {
            nextEl.focus();
            nextEl.setSelectionRange(pos, pos);
          }
        });

        body.querySelectorAll<HTMLButtonElement>("#bpScopeSeg [data-scope]").forEach((btn) => {
          btn.addEventListener("click", () => {
            scope = btn.dataset.scope === "matching" ? "matching" : "all";
            render();
          });
        });

        body.querySelector("#bpSaveCurrentBtn")?.addEventListener("click", () => {
          if (!opts.block) return;
          openPromptModal(
            "Save Block Preset",
            {
              label: `Preset name for ${slotDisplayName(opts.block)} (Slot ${opts.slot + 1})`,
              defaultValue: opts.block.preset_name || slotDisplayName(opts.block),
              placeholder: "e.g. Warm Lead Delay",
              confirmText: "Save Preset",
            },
            async (name) => {
              const res = await apiPost<{ ok: boolean; preset: BlockPresetSummary }>(
                "/api/block-presets/save",
                { slot: opts.slot, name },
              );
              showToast(`Saved block preset "${res.preset.name}"`, true);
              await reloadFromServer();
            },
          );
        });

        body.querySelectorAll<HTMLElement>(".bp-row").forEach((row) => {
          const id = row.dataset.pid!;
          const preset = presets.find((p) => p.id === id);
          if (!preset) return;

          row.querySelector('[data-act="apply"]')?.addEventListener("click", async () => {
            const res = await apiPost<{ ok: boolean; slot: number; name: string; mode: string }>(
              "/api/block-presets/apply",
              { id, slot: opts.slot, insert_after: false },
            );
            close();
            opts.onApplied?.(res);
          });

          row.querySelector('[data-act="insert"]')?.addEventListener("click", async () => {
            const res = await apiPost<{ ok: boolean; slot: number; name: string; mode: string }>(
              "/api/block-presets/apply",
              { id, slot: opts.slot, insert_after: true },
            );
            close();
            opts.onApplied?.(res);
          });

          row.querySelector('[data-act="rename"]')?.addEventListener("click", () => {
            openPromptModal(
              "Rename Block Preset",
              {
                label: "Preset name",
                defaultValue: preset.name,
                confirmText: "Rename",
              },
              async (name) => {
                await apiPost("/api/block-presets/rename", { id, name });
                showToast(`Renamed preset to "${name}"`, true);
                await reloadFromServer();
              },
            );
          });

          row.querySelector('[data-act="delete"]')?.addEventListener("click", async () => {
            await apiPost("/api/block-presets/delete", { id });
            showToast(`Deleted preset "${preset.name}"`, true);
            await reloadFromServer();
          });
        });

        restoreScroll();
      };

      render();
    },
    true,
    "rigfoundry.modalSize.blockPresets",
  );
}

export const DEFAULT_ADVANCED_UI: UiVisibilityConfig = {
  compact_top_menu: false,
  show_slot_badges: true,
  show_di_loop: true,
  show_meters: true,
  show_cpu: true,
  show_editor_presets: true,
  show_editor_slot_nav: true,
  show_map_knobs: true,
  show_slot_strip: true,
};

export const DEFAULT_SIMPLE_UI: UiVisibilityConfig = {
  compact_top_menu: true,
  show_slot_badges: false,
  show_di_loop: false,
  show_meters: false,
  show_cpu: false,
  show_editor_presets: false,
  show_editor_slot_nav: false,
  show_map_knobs: false,
  show_slot_strip: false,
};

export function resolveUiProfiles(cfg?: AppConfig): UiProfilesConfig {
  return {
    advanced: { ...DEFAULT_ADVANCED_UI, ...(cfg?.ui_profiles?.advanced || {}) },
    simple: { ...DEFAULT_SIMPLE_UI, ...(cfg?.ui_profiles?.simple || {}) },
  };
}

export function getActiveUiMode(cfg?: AppConfig): UiMode {
  return cfg?.ui_mode === "simple" ? "simple" : "advanced";
}

export function getActiveUiVisibility(cfg?: AppConfig): UiVisibilityConfig {
  const profiles = resolveUiProfiles(cfg);
  return getActiveUiMode(cfg) === "simple" ? profiles.simple : profiles.advanced;
}

const UI_VISIBILITY_ITEMS: { key: keyof UiVisibilityConfig; label: string; desc: string }[] = [
  {
    key: "compact_top_menu",
    label: "Compact Configuration Menu",
    desc: "Group Audio, MIDI, EQ, Tempo, LAN, Controls, Theme, and Save As under one ⚙ Menu button",
  },
  {
    key: "show_slot_badges",
    label: "Plugin Slot Badges & Chain Hints",
    desc: "Show DSP/AU/VST3 format pills, quality tags, FS badges, drag hint, and Trim Empty button",
  },
  {
    key: "show_di_loop",
    label: "DI Loop Player & Recorder",
    desc: "Show dry guitar DI loop audition & recording controls above the signal chain",
  },
  {
    key: "show_meters",
    label: "Level Meters & Unity Match",
    desc: "Show toolbar IN/OUT meters, stereo popover, IN/OUT meter cards, and per-slot Unity Match",
  },
  {
    key: "show_cpu",
    label: "CPU Usage & Slot Profiler",
    desc: "Show live DSP CPU percentage and per-slot CPU profiler dropdown",
  },
  {
    key: "show_editor_presets",
    label: "Block Editor Preset Controls",
    desc: "Show factory Preset selector and ★ Presets buttons inside the block editor",
  },
  {
    key: "show_editor_slot_nav",
    label: "Block Editor Slot Buttons",
    desc: "Show ‹, ›, + Before, + After, Clear, and Remove Slot buttons (still available on right-click / hold)",
  },
  {
    key: "show_map_knobs",
    label: "Map Knobs & Custom Labels",
    desc: "Show Map Knobs… and Reset Names buttons in the block parameter bar",
  },
  {
    key: "show_slot_strip",
    label: "Slot EQ… Button",
    desc: "Show the Slot EQ… button (EQ graph, Input/Output Gain, Block Mix & Phase modal) in plugin parameters",
  },
];

export function openUiLayoutModal(s: FullStateDto, onSaved?: () => void) {
  let activeMode: UiMode = getActiveUiMode(s.config);
  let editingProfile: UiMode = activeMode;
  const profiles: UiProfilesConfig = resolveUiProfiles(s.config);
  const initialSnapshot = JSON.stringify({ ui_mode: activeMode, ui_profiles: profiles });
  let escHandler: ((ke: KeyboardEvent) => void) | null = null;

  openModalShell(
    "UI Mode & Layout Profiles",
    (body, close) => {
      const render = () => {
        const restoreScroll = beginModalRender(body);
        const cur = profiles[editingProfile];
        body.innerHTML = `
          <div style="display:flex;flex-direction:column;gap:14px">
            <div class="ui-prof-head">
              <div>
                <div class="label-xs" style="margin-bottom:4px">Active Interface Mode</div>
                <div style="font-size:12px;color:var(--muted)">Changes apply automatically when you close this dialog.</div>
              </div>
              <div class="seg" id="uiModeSeg">
                <button type="button" data-mode="simple" class="${activeMode === "simple" ? "active" : ""}">Basic UI</button>
                <button type="button" data-mode="advanced" class="${activeMode === "advanced" ? "active" : ""}">Advanced UI</button>
              </div>
            </div>

            <div class="ui-prof-tabs">
              <span class="label-xs">Customize Profile:</span>
              <div class="seg" id="uiEditSeg">
                <button type="button" data-edit="simple" class="${editingProfile === "simple" ? "active" : ""}">Basic Defaults</button>
                <button type="button" data-edit="advanced" class="${editingProfile === "advanced" ? "active" : ""}">Advanced Defaults</button>
              </div>
              <span style="flex:1"></span>
              <button type="button" class="btn" id="uiResetProfileBtn" style="font-size:12px;padding:4px 9px">Reset ${editingProfile === "simple" ? "Basic" : "Advanced"} Defaults</button>
            </div>

            <div class="ui-prof-list">
              ${UI_VISIBILITY_ITEMS.map(
                (item) => `
                  <label class="ui-prof-item">
                    <input type="checkbox" data-vis="${item.key}" ${cur[item.key] ? "checked" : ""} />
                    <span class="ui-prof-text">
                      <strong>${escapeHtml(item.label)}</strong>
                      <span>${escapeHtml(item.desc)}</span>
                    </span>
                  </label>
                `,
              ).join("")}
            </div>
          </div>
        `;

        body.querySelectorAll<HTMLButtonElement>("#uiModeSeg [data-mode]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const m: UiMode = btn.dataset.mode === "simple" ? "simple" : "advanced";
            activeMode = m;
            editingProfile = m;
            render();
          });
        });

        body.querySelectorAll<HTMLButtonElement>("#uiEditSeg [data-edit]").forEach((btn) => {
          btn.addEventListener("click", () => {
            editingProfile = btn.dataset.edit === "simple" ? "simple" : "advanced";
            render();
          });
        });

        body.querySelector("#uiResetProfileBtn")?.addEventListener("click", () => {
          profiles[editingProfile] =
            editingProfile === "simple" ? { ...DEFAULT_SIMPLE_UI } : { ...DEFAULT_ADVANCED_UI };
          render();
        });

        body.querySelectorAll<HTMLInputElement>("[data-vis]").forEach((cb) => {
          cb.addEventListener("change", () => {
            const k = cb.dataset.vis as keyof UiVisibilityConfig;
            profiles[editingProfile][k] = cb.checked;
          });
        });

        restoreScroll();
      };

      escHandler = (ke: KeyboardEvent) => {
        if (ke.key === "Escape") {
          ke.preventDefault();
          close();
        }
      };
      window.addEventListener("keydown", escHandler);

      render();
    },
    false,
    undefined,
    () => {
      if (escHandler) {
        window.removeEventListener("keydown", escHandler);
        escHandler = null;
      }
      const nextPayload = { ui_mode: activeMode, ui_profiles: profiles };
      if (JSON.stringify(nextPayload) !== initialSnapshot) {
        s.config.ui_mode = activeMode;
        s.config.ui_profiles = JSON.parse(JSON.stringify(profiles));
        apiPost("/api/config/ui", nextPayload)
          .then(() => {
            showToast(`Applied ${activeMode === "simple" ? "Basic" : "Advanced"} UI layout`, true);
            onSaved?.();
          })
          .catch(() => {});
      }
    },
  );
}

interface SyncPluginRef {
  uid: string;
  name: string;
  manufacturer: string;
  format: PluginFormat;
}

interface SyncResourceMeta {
  path: string;
  kind: string;
  size_bytes: number;
  hash: string;
}

interface SyncSubstitutionRule {
  source_name: string;
  source_format?: PluginFormat | null;
  target_uid: string;
  target_name?: string;
  target_format?: PluginFormat | null;
}

interface SyncManifest {
  format_version: number;
  device_name: string;
  platform: string;
  version: string;
  rigs: { id: string; name: string; color: string; updated_at: string; slot_count: number; plugins: SyncPluginRef[]; resources: string[] }[];
  setlists: { id: string; name: string; rig_ids: string[] }[];
  block_presets: { id: string; name: string; plugin_uid: string; plugin_name: string; format: PluginFormat }[];
  global_eq_presets: string[];
  resources: SyncResourceMeta[];
  plugins: SyncPluginRef[];
  substitutions?: SyncSubstitutionRule[];
}

interface SyncPluginCheck {
  slot: number;
  name: string;
  format: PluginFormat;
  status: "exact" | "mapped" | "missing";
  mapped_to_uid?: string;
  mapped_to_name?: string;
  mapped_to_format?: PluginFormat;
  via_rule?: boolean;
}

interface SyncRigPreview {
  id: string;
  name: string;
  change: "new" | "update" | "same";
  compatibility: "ready" | "mapped" | "partial";
  plugin_checks: SyncPluginCheck[];
  missing_resources: string[];
}

interface SyncPreviewReport {
  target_device: string;
  target_platform: string;
  rigs: SyncRigPreview[];
  block_presets: { id: string; name: string; change: string; compatibility: string; mapped_to_name?: string }[];
  setlists_count: number;
  eq_presets_count: number;
  missing_resources: string[];
  missing_bytes: number;
}

interface SyncImportResult {
  ok: boolean;
  rigs_added: number;
  rigs_updated: number;
  rigs_skipped: number;
  setlists_synced: number;
  block_presets_synced: number;
  eq_presets_synced: number;
  resources_written: number;
  plugins_mapped: number;
  missing_plugins: string[];
}

function normalizePeerBaseUrl(raw: string): string {
  let u = raw.trim().replace(/\/+$/, "");
  if (u && !/^https?:\/\//i.test(u)) {
    u = `http://${u}`;
  }
  return u;
}

function formatBytesShort(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function openSyncModal(s: FullStateDto, onSynced?: () => void) {
  let tab: "lan" | "bundle" = "lan";
  let peerUrl = s.config.sync_peer_url || "";
  let direction: "push" | "pull" = "push";
  let autoMapPlugins = true;
  let overwriteExisting = true;
  let includeExtras = true;
  let includeResources = true;

  let localManifest: SyncManifest | null = null;
  let peerManifest: SyncManifest | null = null;
  let pushPreview: SyncPreviewReport | null = null;
  let pullPreview: SyncPreviewReport | null = null;
  let selectedRigIds = new Set<string>();
  let discoveredPeers: { instance_id: string; device_name: string; platform: string; version: string; url: string; ip: string; port: number; rig_count: number }[] = [];
  let scanningPeers = false;
  let busyMsg: string | null = null;
  let errMsg: string | null = null;

  const fetchJson = async <T>(url: string, init?: RequestInit): Promise<T> => {
    const res = await fetch(url, init);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error((data as { error?: string }).error || `HTTP ${res.status}`);
    }
    return data as T;
  };

  openModalShell(
    "Cross-Platform Sync & Backup",
    (body, close) => {
      const resetRigSelectionForDirection = () => {
        const prev = direction === "push" ? pushPreview : pullPreview;
        selectedRigIds = new Set<string>();
        if (prev) {
          for (const r of prev.rigs) {
            if (r.change !== "same") {
              selectedRigIds.add(r.id);
            }
          }
          if (selectedRigIds.size === 0) {
            for (const r of prev.rigs) selectedRigIds.add(r.id);
          }
        }
      };

      const scanLanPeers = async () => {
        scanningPeers = true;
        render();
        try {
          const res = await fetchJson<{ ok: boolean; peers: typeof discoveredPeers }>("/api/sync/peers");
          discoveredPeers = res.peers || [];
        } catch {
          // keep previous list on transient error
        } finally {
          scanningPeers = false;
          render();
        }
      };

      const connectPeer = async () => {
        const cleanUrl = normalizePeerBaseUrl(peerUrl);
        if (!cleanUrl) {
          errMsg = "Enter a peer RigFoundry URL (e.g. http://rig-unit.local:8787)";
          render();
          return;
        }
        peerUrl = cleanUrl;
        errMsg = null;
        busyMsg = `Connecting to ${cleanUrl}…`;
        render();
        try {
          await apiPost("/api/config/sync-peer", { url: cleanUrl }).catch(() => {});
          const [loc, rem] = await Promise.all([
            fetchJson<SyncManifest>("/api/sync/manifest"),
            fetchJson<SyncManifest>(`${cleanUrl}/api/sync/manifest`),
          ]);
          localManifest = loc;
          peerManifest = rem;
          busyMsg = "Comparing rigs, plugins, and local captures…";
          render();
          const [pushP, pullP] = await Promise.all([
            fetchJson<SyncPreviewReport>(`${cleanUrl}/api/sync/preview`, {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(loc),
            }),
            fetchJson<SyncPreviewReport>("/api/sync/preview", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(rem),
            }),
          ]);
          pushPreview = pushP;
          pullPreview = pullP;
          resetRigSelectionForDirection();
          busyMsg = null;
          render();
        } catch (e) {
          busyMsg = null;
          errMsg = `Could not reach ${cleanUrl}: ${e instanceof Error ? e.message : String(e)}`;
          render();
        }
      };

      const refreshActivePreview = async () => {
        const cleanUrl = normalizePeerBaseUrl(peerUrl);
        if (!localManifest || !peerManifest || !cleanUrl) return;
        const [pushP, pullP] = await Promise.all([
          fetchJson<SyncPreviewReport>(`${cleanUrl}/api/sync/preview`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(localManifest),
          }),
          fetchJson<SyncPreviewReport>("/api/sync/preview", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(peerManifest),
          }),
        ]);
        pushPreview = pushP;
        pullPreview = pullP;
      };

      const saveDstSubstitutions = async (nextRules: SyncSubstitutionRule[]) => {
        const cleanUrl = normalizePeerBaseUrl(peerUrl);
        const dstBase = direction === "push" ? cleanUrl : "";
        const dstManifest = direction === "push" ? peerManifest : localManifest;
        if (!dstManifest) return;
        errMsg = null;
        busyMsg = `Updating plugin substitution rules on ${dstManifest.device_name}…`;
        render();
        try {
          const res = await fetchJson<{ ok: boolean; rules: SyncSubstitutionRule[] }>(`${dstBase}/api/sync/substitutions`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ rules: nextRules }),
          });
          dstManifest.substitutions = res.rules || [];
          await refreshActivePreview();
          busyMsg = null;
          render();
        } catch (e) {
          busyMsg = null;
          errMsg = `Could not save substitution rule: ${e instanceof Error ? e.message : String(e)}`;
          render();
        }
      };

      const runLanSync = async () => {
        const cleanUrl = normalizePeerBaseUrl(peerUrl);
        const preview = direction === "push" ? pushPreview : pullPreview;
        if (!preview || !localManifest || !peerManifest) return;
        const srcBase = direction === "push" ? "" : cleanUrl;
        const dstBase = direction === "push" ? cleanUrl : "";
        const rigIds = Array.from(selectedRigIds);

        errMsg = null;
        busyMsg = "Preparing sync…";
        render();

        try {
          // 1. Stream missing .nam / .wav resources directly one-by-one so large libraries never hit body limits
          let streamedCount = 0;
          if (includeResources && preview.missing_resources.length > 0) {
            const total = preview.missing_resources.length;
            for (let i = 0; i < total; i++) {
              const relPath = preview.missing_resources[i];
              busyMsg = `Transferring capture ${i + 1}/${total}: ${relPath}`;
              render();
              const dl = await fetch(`${srcBase}/api/sync/resource?path=${encodeURIComponent(relPath)}`);
              if (!dl.ok) continue;
              const blob = await dl.arrayBuffer();
              const up = await fetch(`${dstBase}/api/sync/resource?path=${encodeURIComponent(relPath)}`, {
                method: "POST",
                headers: { "Content-Type": "application/octet-stream" },
                body: blob,
              });
              if (up.ok) streamedCount += 1;
            }
          }

          // 2. Export selected rigs/setlists/presets (without re-embedding resources already streamed)
          busyMsg = direction === "push" ? `Pushing rigs to ${peerManifest.device_name}…` : `Pulling rigs from ${peerManifest.device_name}…`;
          render();
          const bundle = await fetchJson<Record<string, unknown>>(`${srcBase}/api/sync/export`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({
              rig_ids: rigIds,
              include_setlists: includeExtras,
              include_block_presets: includeExtras,
              include_global_eq: includeExtras,
              include_resources: false,
            }),
          });

          const res = await fetchJson<SyncImportResult>(`${dstBase}/api/sync/import`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({
              bundle,
              auto_map_plugins: autoMapPlugins,
              overwrite_existing: overwriteExisting,
            }),
          });

          busyMsg = null;
          const parts: string[] = [];
          if (res.rigs_added > 0) parts.push(`${res.rigs_added} added`);
          if (res.rigs_updated > 0) parts.push(`${res.rigs_updated} updated`);
          if (streamedCount > 0) parts.push(`${streamedCount} captures transferred`);
          if (res.block_presets_synced > 0) parts.push(`${res.block_presets_synced} presets`);
          if (res.plugins_mapped > 0) parts.push(`${res.plugins_mapped} plugins auto-mapped`);
          showToast(
            `${direction === "push" ? "Pushed to" : "Pulled from"} ${peerManifest.device_name}: ${parts.join(", ") || "up to date"}`,
            true,
          );
          onSynced?.();
          await connectPeer();
        } catch (e) {
          busyMsg = null;
          errMsg = `Sync failed: ${e instanceof Error ? e.message : String(e)}`;
          render();
        }
      };

      const render = () => {
        const restoreScroll = beginModalRender(body);
        const activePreview = direction === "push" ? pushPreview : pullPreview;
        const dstManifest = direction === "push" ? peerManifest : localManifest;
        const dstRules: SyncSubstitutionRule[] = dstManifest?.substitutions || [];
        const dstPlugins: SyncPluginRef[] = dstManifest?.plugins || [];
        const missingUnique: { name: string; format: PluginFormat }[] = [];
        if (activePreview) {
          const seen = new Set<string>();
          for (const r of activePreview.rigs) {
            for (const c of r.plugin_checks) {
              if (c.status === "missing") {
                const k = `${c.name.toLowerCase()}|${c.format}`;
                if (!seen.has(k)) {
                  seen.add(k);
                  missingUnique.push({ name: c.name, format: c.format });
                }
              }
            }
          }
          missingUnique.sort((a, b) => a.name.localeCompare(b.name));
        }

        const buildPluginOptionsHtml = (): string => {
          const groups: { label: string; fmt: PluginFormat }[] = [
            { label: "Built-in DSP", fmt: "builtin" },
            { label: "VST3", fmt: "vst3" },
            { label: "LV2", fmt: "lv2" },
            { label: "AudioUnit (AU)", fmt: "au" },
          ];
          return groups
            .map((g) => {
              const items = dstPlugins
                .filter((p) => p.format === g.fmt)
                .slice()
                .sort((a, b) => a.name.localeCompare(b.name));
              if (items.length === 0) return "";
              return `<optgroup label="${g.label}">${items
                .map((p) => `<option value="${escapeHtml(p.uid)}">${escapeHtml(p.name)} (${p.format.toUpperCase()})</option>`)
                .join("")}</optgroup>`;
            })
            .join("");
        };
        const pluginOptionsHtml = missingUnique.length > 0 ? buildPluginOptionsHtml() : "";
        const lv2Count = peerManifest ? peerManifest.plugins.filter((p) => p.format === "lv2").length : 0;
        const vstCount = peerManifest ? peerManifest.plugins.filter((p) => p.format === "vst3").length : 0;
        const auCount = peerManifest ? peerManifest.plugins.filter((p) => p.format === "au").length : 0;

        body.innerHTML = `
          <div style="display:flex;flex-direction:column;gap:12px">
            <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap">
              <div class="seg" id="syncTabSeg">
                <button type="button" data-tab="lan" class="${tab === "lan" ? "active" : ""}">⇄ LAN Device Sync</button>
                <button type="button" data-tab="bundle" class="${tab === "bundle" ? "active" : ""}">📦 Offline .rigbundle</button>
              </div>
              ${
                localManifest
                  ? `<span class="label-xs">This Device: ${escapeHtml(localManifest.device_name)} (${escapeHtml(localManifest.platform)})</span>`
                  : ""
              }
            </div>

            ${errMsg ? `<div class="sync-alert err">${escapeHtml(errMsg)}</div>` : ""}
            ${busyMsg ? `<div class="sync-alert busy">⏳ ${escapeHtml(busyMsg)}</div>` : ""}

            ${
              tab === "lan"
                ? `
              <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap">
                <input type="text" class="input-field" id="syncPeerInput" value="${escapeHtml(peerUrl)}" placeholder="Peer RigFoundry URL, e.g. http://rig-unit.local:8787" style="flex:1;min-width:220px" />
                <button type="button" class="btn primary" id="syncConnectBtn" ${busyMsg ? "disabled" : ""}>Connect &amp; Compare</button>
              </div>

              <div class="sync-peers-bar">
                <span class="label-xs">Nearby Devices:</span>
                ${
                  discoveredPeers.length > 0
                    ? discoveredPeers
                        .map(
                          (p) =>
                            `<button type="button" class="btn sync-peer-chip ${normalizePeerBaseUrl(peerUrl) === p.url ? "active-pill" : ""}" data-pick-peer="${escapeHtml(p.url)}" title="Connect to ${escapeHtml(p.device_name)} (${escapeHtml(p.url)})"><span class="sync-peer-dot"></span>${escapeHtml(p.device_name)} <span style="opacity:.7">(${escapeHtml(p.platform)} · ${p.rig_count} rigs)</span></button>`,
                        )
                        .join("")
                    : `<span style="font-size:11px;color:var(--muted)">${scanningPeers ? "Scanning local network…" : "None detected yet"}</span>`
                }
                <button type="button" class="btn" id="syncScanPeersBtn" style="padding:3px 8px;font-size:11px;margin-left:auto" ${scanningPeers ? "disabled" : ""}>${scanningPeers ? "Scanning…" : "↻ Scan LAN"}</button>
              </div>

              ${
                peerManifest && activePreview
                  ? `
                <div class="sync-peer-card">
                  <div>
                    <div style="font-weight:600;font-size:13px">${escapeHtml(peerManifest.device_name)} <span class="pill">${escapeHtml(peerManifest.platform)}</span> <span class="pill">v${escapeHtml(peerManifest.version)}</span></div>
                    <div style="font-size:11px;color:var(--muted);margin-top:2px">${peerManifest.rigs.length} rigs · ${peerManifest.resources.length} local captures · ${auCount ? `${auCount} AU · ` : ""}${vstCount} VST3 · ${lv2Count} LV2</div>
                  </div>
                  <div class="seg" id="syncDirSeg">
                    <button type="button" data-dir="push" class="${direction === "push" ? "active" : ""}">Push → ${escapeHtml(peerManifest.device_name)}</button>
                    <button type="button" data-dir="pull" class="${direction === "pull" ? "active" : ""}">Pull ← ${escapeHtml(peerManifest.device_name)}</button>
                  </div>
                </div>

                <div style="display:flex;gap:12px;flex-wrap:wrap;font-size:12px;color:var(--muted)">
                  <label style="display:inline-flex;align-items:center;gap:5px;cursor:pointer"><input type="checkbox" id="syncOptMap" ${autoMapPlugins ? "checked" : ""} /> Auto-map plugins (AU ↔ VST3 ↔ LV2 &amp; rules)</label>
                  <label style="display:inline-flex;align-items:center;gap:5px;cursor:pointer"><input type="checkbox" id="syncOptOver" ${overwriteExisting ? "checked" : ""} /> Overwrite existing rigs</label>
                  <label style="display:inline-flex;align-items:center;gap:5px;cursor:pointer"><input type="checkbox" id="syncOptExtras" ${includeExtras ? "checked" : ""} /> Setlists, Block Presets &amp; EQ</label>
                  <label style="display:inline-flex;align-items:center;gap:5px;cursor:pointer"><input type="checkbox" id="syncOptRes" ${includeResources ? "checked" : ""} /> Missing .nam/.wav (${activePreview.missing_resources.length} · ${formatBytesShort(activePreview.missing_bytes)})</label>
                </div>

                ${
                  missingUnique.length > 0 || dstRules.length > 0
                    ? `
                <div class="sync-subs-card">
                  <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;margin-bottom:6px">
                    <span class="label-xs">Plugin Substitution Rules (saved on ${escapeHtml(activePreview.target_device)})</span>
                    ${dstRules.length > 0 ? `<span style="font-size:11px;color:var(--muted)">${dstRules.length} active rule${dstRules.length === 1 ? "" : "s"}</span>` : ""}
                  </div>
                  ${missingUnique
                    .map(
                      (m) => `
                    <div class="sync-sub-row">
                      <span class="sync-sub-src"><strong>${escapeHtml(m.name)}</strong> <span class="pill">${escapeHtml(m.format.toUpperCase())}</span> →</span>
                      <select class="input-field sync-sub-sel" data-sub-src="${escapeHtml(m.name)}" data-sub-fmt="${escapeHtml(m.format)}" ${busyMsg ? "disabled" : ""}>
                        <option value="">Choose substitute on ${escapeHtml(activePreview.target_device)}…</option>
                        ${pluginOptionsHtml}
                      </select>
                    </div>`,
                    )
                    .join("")}
                  ${
                    dstRules.length > 0
                      ? `<div class="sync-sub-chips">
                          ${dstRules
                            .map(
                              (rule, idx) => `
                            <span class="sync-sub-chip">
                              <span>${escapeHtml(rule.source_name)}${rule.source_format ? ` (${escapeHtml(rule.source_format.toUpperCase())})` : ""} → <strong>${escapeHtml(rule.target_name || rule.target_uid)}</strong>${rule.target_format ? ` (${escapeHtml(rule.target_format.toUpperCase())})` : ""}</span>
                              <button type="button" class="sync-sub-del" data-del-sub="${idx}" title="Remove substitution rule" ${busyMsg ? "disabled" : ""}>✕</button>
                            </span>`,
                            )
                            .join("")}
                        </div>`
                      : ""
                  }
                </div>`
                    : ""
                }

                <div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
                  <span class="label-xs">Rigs (${selectedRigIds.size} of ${activePreview.rigs.length} selected)</span>
                  <div style="display:flex;gap:6px">
                    <button type="button" class="btn" id="syncSelAll" style="padding:3px 8px;font-size:11px">Select All</button>
                    <button type="button" class="btn" id="syncSelCompat" style="padding:3px 8px;font-size:11px">Compatible Only</button>
                    <button type="button" class="btn" id="syncSelNone" style="padding:3px 8px;font-size:11px">None</button>
                  </div>
                </div>

                <div class="sync-list">
                  ${
                    activePreview.rigs.length === 0
                      ? `<div class="bp-empty">No rigs on source device.</div>`
                      : activePreview.rigs
                          .map((r) => {
                            const checked = selectedRigIds.has(r.id);
                            const mapped = r.plugin_checks.filter((c) => c.status === "mapped");
                            const missing = r.plugin_checks.filter((c) => c.status === "missing");
                            const compatPill =
                              r.compatibility === "ready"
                                ? `<span class="pill builtin">✓ Ready</span>`
                                : r.compatibility === "mapped"
                                  ? `<span class="pill lv2">⇄ Mapped (${mapped.length})</span>`
                                  : `<span class="pill warn">⚠ Missing (${missing.length})</span>`;
                            const changePill =
                              r.change === "new"
                                ? `<span class="pill au">New</span>`
                                : r.change === "update"
                                  ? `<span class="pill vst3">Update</span>`
                                  : `<span class="pill">Same</span>`;
                            const detailLines: string[] = [];
                            if (mapped.length > 0) {
                              detailLines.push(
                                `Maps: ${mapped
                                  .map((m) =>
                                    m.via_rule && m.mapped_to_name
                                      ? `${m.name} → ${m.mapped_to_name} (${(m.mapped_to_format || "").toUpperCase()} · rule)`
                                      : `${m.name} (${m.format.toUpperCase()} → ${(m.mapped_to_format || "").toUpperCase()})`,
                                  )
                                  .join(", ")}`,
                              );
                            }
                            if (missing.length > 0) {
                              detailLines.push(
                                `Not on ${activePreview.target_device}: ${missing.map((m) => `${m.name} (${m.format.toUpperCase()})`).join(", ")}`,
                              );
                            }
                            if (r.missing_resources.length > 0) {
                              detailLines.push(`Will copy ${r.missing_resources.length} capture file${r.missing_resources.length === 1 ? "" : "s"}`);
                            }
                            return `
                              <label class="sync-row">
                                <input type="checkbox" data-rig-chk="${escapeHtml(r.id)}" ${checked ? "checked" : ""} />
                                <div class="sync-meta">
                                  <div class="sync-title">${escapeHtml(r.name)}</div>
                                  ${detailLines.length > 0 ? `<div class="sync-sub">${escapeHtml(detailLines.join(" · "))}</div>` : `<div class="sync-sub">100% compatible on ${escapeHtml(activePreview.target_device)}</div>`}
                                </div>
                                <div class="sync-pills">${changePill}${compatPill}</div>
                              </label>
                            `;
                          })
                          .join("")
                  }
                </div>

                <div style="display:flex;justify-content:flex-end;gap:8px;padding-top:6px;border-top:1px solid var(--line)">
                  <button type="button" class="btn" data-close-sync>Close</button>
                  <button type="button" class="btn primary" id="syncRunBtn" ${busyMsg || (selectedRigIds.size === 0 && !includeExtras && !includeResources) ? "disabled" : ""}>
                    ${direction === "push" ? `Push ${selectedRigIds.size} Rig${selectedRigIds.size === 1 ? "" : "s"} → ${escapeHtml(peerManifest.device_name)}` : `Pull ${selectedRigIds.size} Rig${selectedRigIds.size === 1 ? "" : "s"} ← ${escapeHtml(peerManifest.device_name)}`}
                  </button>
                </div>
              `
                  : `<div class="bp-empty">Enter another RigFoundry machine's LAN URL (such as your Linux floor unit <code>http://rig-unit.local:8787</code>) and click <strong>Connect &amp; Compare</strong> to preview cross-platform compatibility before syncing.</div>`
              }
            `
                : `
              <div class="sync-bundle-grid">
                <div class="sync-bundle-card">
                  <h4>Export Portable Backup (.rigbundle.json)</h4>
                  <p style="font-size:12px;color:var(--muted);margin:0">Packages all your Rigs, Setlists, Global Block Presets, Global EQ Presets, and referenced local <code>.nam</code> / <code>.wav</code> files into a single self-contained file for backup or USB transfer.</p>
                  <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;cursor:pointer"><input type="checkbox" id="bndIncRes" ${includeResources ? "checked" : ""} /> Embed local .nam &amp; .wav captures</label>
                  <button type="button" class="btn primary" id="bndExportBtn" ${busyMsg ? "disabled" : ""}>⬇ Export .rigbundle.json</button>
                </div>

                <div class="sync-bundle-card">
                  <h4>Import Backup Bundle (.rigbundle.json)</h4>
                  <p style="font-size:12px;color:var(--muted);margin:0">Restores rigs, presets, and embedded captures into this device's local library, automatically mapping AU ↔ VST3 ↔ LV2 plugins where available.</p>
                  <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;cursor:pointer"><input type="checkbox" id="bndAutoMap" ${autoMapPlugins ? "checked" : ""} /> Auto-map cross-platform plugins</label>
                  <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;cursor:pointer"><input type="checkbox" id="bndOver" ${overwriteExisting ? "checked" : ""} /> Overwrite existing rigs with same ID</label>
                  <button type="button" class="btn primary" id="bndImportBtn" ${busyMsg ? "disabled" : ""}>⬆ Choose .rigbundle.json to Import…</button>
                  <input type="file" id="bndImportFile" accept=".json,.rigbundle,application/json" hidden />
                </div>
              </div>
            `
            }
          </div>
        `;

        body.querySelectorAll<HTMLButtonElement>("#syncTabSeg [data-tab]").forEach((btn) => {
          btn.addEventListener("click", () => {
            tab = btn.dataset.tab === "bundle" ? "bundle" : "lan";
            errMsg = null;
            render();
          });
        });

        const peerInput = body.querySelector<HTMLInputElement>("#syncPeerInput");
        peerInput?.addEventListener("input", () => {
          peerUrl = peerInput.value;
        });
        peerInput?.addEventListener("keydown", (ke) => {
          if (ke.key === "Enter") {
            ke.preventDefault();
            connectPeer();
          }
        });
        body.querySelector("#syncConnectBtn")?.addEventListener("click", connectPeer);
        body.querySelector("#syncScanPeersBtn")?.addEventListener("click", scanLanPeers);
        body.querySelectorAll<HTMLButtonElement>("[data-pick-peer]").forEach((btn) => {
          btn.addEventListener("click", () => {
            peerUrl = btn.dataset.pickPeer || "";
            connectPeer();
          });
        });

        body.querySelectorAll<HTMLButtonElement>("#syncDirSeg [data-dir]").forEach((btn) => {
          btn.addEventListener("click", () => {
            direction = btn.dataset.dir === "pull" ? "pull" : "push";
            resetRigSelectionForDirection();
            render();
          });
        });

        body.querySelector<HTMLInputElement>("#syncOptMap")?.addEventListener("change", (e) => {
          autoMapPlugins = (e.target as HTMLInputElement).checked;
        });
        body.querySelector<HTMLInputElement>("#syncOptOver")?.addEventListener("change", (e) => {
          overwriteExisting = (e.target as HTMLInputElement).checked;
        });
        body.querySelector<HTMLInputElement>("#syncOptExtras")?.addEventListener("change", (e) => {
          includeExtras = (e.target as HTMLInputElement).checked;
          render();
        });
        body.querySelector<HTMLInputElement>("#syncOptRes")?.addEventListener("change", (e) => {
          includeResources = (e.target as HTMLInputElement).checked;
          render();
        });

        body.querySelectorAll<HTMLSelectElement>("[data-sub-src]").forEach((sel) => {
          sel.addEventListener("change", () => {
            const targetUid = sel.value;
            const sourceName = sel.dataset.subSrc || "";
            if (!targetUid || !sourceName) return;
            const targetRef = dstPlugins.find((p) => p.uid === targetUid);
            const next = [
              ...dstRules.filter((r) => r.source_name.toLowerCase() !== sourceName.toLowerCase()),
              {
                source_name: sourceName,
                source_format: null,
                target_uid: targetUid,
                target_name: targetRef?.name || targetUid,
                target_format: targetRef?.format || null,
              },
            ];
            saveDstSubstitutions(next);
          });
        });

        body.querySelectorAll<HTMLButtonElement>("[data-del-sub]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const idx = Number(btn.dataset.delSub);
            if (!Number.isFinite(idx)) return;
            const next = dstRules.filter((_, i) => i !== idx);
            saveDstSubstitutions(next);
          });
        });

        body.querySelector("#syncSelAll")?.addEventListener("click", () => {
          if (!activePreview) return;
          selectedRigIds = new Set(activePreview.rigs.map((r) => r.id));
          render();
        });
        body.querySelector("#syncSelCompat")?.addEventListener("click", () => {
          if (!activePreview) return;
          selectedRigIds = new Set(
            activePreview.rigs.filter((r) => r.compatibility !== "partial").map((r) => r.id),
          );
          render();
        });
        body.querySelector("#syncSelNone")?.addEventListener("click", () => {
          selectedRigIds = new Set();
          render();
        });

        body.querySelectorAll<HTMLInputElement>("[data-rig-chk]").forEach((cb) => {
          cb.addEventListener("change", () => {
            const id = cb.dataset.rigChk!;
            if (cb.checked) selectedRigIds.add(id);
            else selectedRigIds.delete(id);
            render();
          });
        });

        body.querySelector("#syncRunBtn")?.addEventListener("click", runLanSync);
        body.querySelector("[data-close-sync]")?.addEventListener("click", close);

        // Offline Bundle tab handlers
        body.querySelector<HTMLInputElement>("#bndIncRes")?.addEventListener("change", (e) => {
          includeResources = (e.target as HTMLInputElement).checked;
        });
        body.querySelector<HTMLInputElement>("#bndAutoMap")?.addEventListener("change", (e) => {
          autoMapPlugins = (e.target as HTMLInputElement).checked;
        });
        body.querySelector<HTMLInputElement>("#bndOver")?.addEventListener("change", (e) => {
          overwriteExisting = (e.target as HTMLInputElement).checked;
        });

        body.querySelector("#bndExportBtn")?.addEventListener("click", async () => {
          busyMsg = "Exporting portable .rigbundle.json…";
          errMsg = null;
          render();
          try {
            const bundle = await fetchJson<Record<string, unknown>>("/api/sync/export", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({
                include_setlists: true,
                include_block_presets: true,
                include_global_eq: true,
                include_resources: includeResources,
              }),
            });
            const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: "application/json" });
            const a = document.createElement("a");
            a.href = URL.createObjectURL(blob);
            const stamp = new Date().toISOString().slice(0, 10);
            a.download = `RigFoundry_Backup_${stamp}.rigbundle.json`;
            a.click();
            busyMsg = null;
            showToast("Exported portable .rigbundle.json backup", true);
            render();
          } catch (e) {
            busyMsg = null;
            errMsg = `Export failed: ${e instanceof Error ? e.message : String(e)}`;
            render();
          }
        });

        const fileInp = body.querySelector<HTMLInputElement>("#bndImportFile");
        body.querySelector("#bndImportBtn")?.addEventListener("click", () => fileInp?.click());
        fileInp?.addEventListener("change", async () => {
          const f = fileInp.files?.[0];
          if (!f) return;
          busyMsg = `Importing ${f.name}…`;
          errMsg = null;
          render();
          try {
            const txt = await f.text();
            const bundle = JSON.parse(txt);
            const res = await fetchJson<SyncImportResult>("/api/sync/import", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({
                bundle,
                auto_map_plugins: autoMapPlugins,
                overwrite_existing: overwriteExisting,
              }),
            });
            busyMsg = null;
            fileInp.value = "";
            showToast(
              `Imported ${res.rigs_added} new & ${res.rigs_updated} updated rigs, ${res.resources_written} captures${res.plugins_mapped > 0 ? `, ${res.plugins_mapped} mapped` : ""}`,
              true,
            );
            onSynced?.();
            render();
          } catch (e) {
            busyMsg = null;
            errMsg = `Import failed: ${e instanceof Error ? e.message : String(e)}`;
            render();
          }
        });

        restoreScroll();
      };

      // Load local manifest & discover nearby LAN peers immediately
      scanLanPeers();
      fetchJson<SyncManifest>("/api/sync/manifest")
        .then((m) => {
          localManifest = m;
          render();
          if (peerUrl) {
            connectPeer();
          }
        })
        .catch(() => render());
    },
    true,
    "rigfoundry.modalSize.sync",
  );
}
