import { blockAccentColor, blockGlyphSvg } from "./icons";
import { escapeHtml } from "./knobs";
import { slotDisplayCategory, slotDisplayName, type Rig, type SlotBlock } from "./types";

export type ChainSelection =
  | { kind: "in" }
  | { kind: "mix" }
  | { kind: "out" }
  | { kind: "slot"; slot: number };

export interface ChainCallbacks {
  onSelect: (sel: ChainSelection) => void;
  onToggleBypass: (slot: number, nextEnabled: boolean) => void;
  onMoveSlot: (from: number, to: number, targetLane?: number, insert?: boolean) => void;
  onEmptySlotClick: (slot: number, lane: number) => void;
  onInsertInSplit?: (insertAt: number, lane: number) => void;
  onAddSlot: () => void;
  onDeleteSlot: (slot: number) => void;
  onSlotContextMenu?: (slot: number, anchorEl: HTMLElement) => void;
  onQuickMidiLearn?: (slot: number) => void;
}

// Track last click across DOM re-renders so double-click to bypass ALWAYS works cleanly.
let lastClickSlot: number | null = null;
let lastClickTime = 0;

interface PlacedNode {
  x: number;
  y: number;
  slotIndex: number;
  lane: number;
  block: SlotBlock | null;
  insertAt?: number;
}

interface SplitWire {
  splitX: number;
  mixX: number;
}

/** Returns true if `slotIdx` currently lies inside an active Signal Splitter -> Signal Mixer section. */
export function isSlotInsideSplit(rig: Rig, slotIdx: number): boolean {
  let inSplit = false;
  for (let i = 0; i < rig.slots.length; i++) {
    const b = rig.slots[i];
    if (i === slotIdx) {
      return inSplit && (!b || (b.plugin_uid !== "builtin:split" && b.plugin_uid !== "builtin:mix"));
    }
    if (b?.plugin_uid === "builtin:split") inSplit = true;
    else if (b?.plugin_uid === "builtin:mix") inSplit = false;
  }
  return false;
}

export interface ChainRenderOptions {
  showSlotBadges?: boolean;
  midiLearnTarget?: Record<string, unknown> | null;
}

export function renderSignalChain(
  container: HTMLElement,
  rig: Rig,
  selected: ChainSelection,
  cb: ChainCallbacks,
  options?: ChainRenderOptions,
) {
  const showSlotBadges = options?.showSlotBadges !== false;
  const slots = rig.slots;
  const hasAnySplit = slots.some((b) => b?.plugin_uid === "builtin:split");
  const colPitch = 94;
  const padX = 44;
  const yMain = hasAnySplit ? 64 : 58;
  const yBranch = 166;
  const height = hasAnySplit ? 236 : 138;

  const placed: PlacedNode[] = [];
  const splitWires: SplitWire[] = [];

  let col = 0;
  const colToX = (c: number) => padX + c * colPitch;
  const inX = colToX(col++);

  let i = 0;
  while (i < slots.length) {
    const b = slots[i];
    if (b && b.plugin_uid === "builtin:split") {
      const splitX = colToX(col++);
      placed.push({ x: splitX, y: yMain, slotIndex: i, lane: 0, block: b });

      // Find matching Signal Mixer after this splitter (or end of slots)
      let mixIdx = -1;
      for (let j = i + 1; j < slots.length; j++) {
        if (slots[j]?.plugin_uid === "builtin:mix") {
          mixIdx = j;
          break;
        }
        if (slots[j]?.plugin_uid === "builtin:split") {
          // Next splitter starts a new section
          break;
        }
      }

      const endIdx = mixIdx >= 0 ? mixIdx : slots.length;
      const laneAOcc: number[] = [];
      const laneBOcc: number[] = [];
      const empties: number[] = [];

      for (let j = i + 1; j < endIdx; j++) {
        const sb = slots[j];
        if (!sb) empties.push(j);
        else if (sb.lane === 1) laneBOcc.push(j);
        else laneAOcc.push(j);
      }

      // Distribute empty slots across Path A and Path B so both lanes always have clear "+" slots & drop targets
      const laneAItems: { slotIndex: number; block: SlotBlock | null; insertAt?: number }[] = laneAOcc.map((idx) => ({
        slotIndex: idx,
        block: slots[idx],
      }));
      const laneBItems: { slotIndex: number; block: SlotBlock | null; insertAt?: number }[] = laneBOcc.map((idx) => ({
        slotIndex: idx,
        block: slots[idx],
      }));

      // Allocate available empty slots between Lane A and Lane B cleanly
      if (empties.length === 1) {
        laneAItems.push({ slotIndex: empties[0], block: null });
        laneBItems.push({ slotIndex: -1, block: null, insertAt: endIdx });
      } else if (empties.length >= 2) {
        const half = Math.ceil(empties.length / 2);
        for (let k = 0; k < half; k++) laneAItems.push({ slotIndex: empties[k], block: null });
        for (let k = half; k < empties.length; k++) laneBItems.push({ slotIndex: empties[k], block: null });
      } else {
        // Both lanes full -> still offer a "+" insert button on each lane if under 32 slots
        if (slots.length < 32) {
          laneAItems.push({ slotIndex: -1, block: null, insertAt: endIdx });
          laneBItems.push({ slotIndex: -1, block: null, insertAt: endIdx });
        }
      }

      const spanCols = Math.max(laneAItems.length, laneBItems.length, 1);
      const startCol = col;

      laneAItems.forEach((item, k) => {
        placed.push({
          x: colToX(startCol + k),
          y: yMain,
          slotIndex: item.slotIndex,
          lane: 0,
          block: item.block,
          insertAt: item.insertAt,
        });
      });
      laneBItems.forEach((item, k) => {
        placed.push({
          x: colToX(startCol + k),
          y: yBranch,
          slotIndex: item.slotIndex,
          lane: 1,
          block: item.block,
          insertAt: item.insertAt,
        });
      });

      col = startCol + spanCols;

      if (mixIdx >= 0) {
        const mixX = colToX(col++);
        placed.push({ x: mixX, y: yMain, slotIndex: mixIdx, lane: 0, block: slots[mixIdx] });
        splitWires.push({ splitX, mixX });
        i = mixIdx + 1;
      } else {
        // No Mixer yet -> visually merge right before OUT
        const outPreviewX = colToX(col);
        splitWires.push({ splitX, mixX: outPreviewX });
        i = endIdx;
      }
    } else {
      placed.push({ x: colToX(col++), y: yMain, slotIndex: i, lane: 0, block: b });
      i += 1;
    }
  }

  // Optional "+ Slot" button column right before OUT (when < 32 slots)
  const canAddMore = slots.length < 32;
  const addSlotX = canAddMore ? colToX(col++) : -1;
  const outX = colToX(col++);
  const totalWidth = Math.max(outX + padX + 16, container.clientWidth || 820);

  // Build SVG wires
  let wires = `<path d="M ${inX} ${yMain} L ${outX} ${yMain}" />`;
  for (const sw of splitWires) {
    const r = 16;
    const jx = sw.splitX + 34;
    const mx = sw.mixX - 34;
    if (mx > jx + r * 2) {
      wires += `<path d="M ${jx} ${yMain} L ${jx} ${yBranch - r} Q ${jx} ${yBranch} ${jx + r} ${yBranch} L ${mx - r} ${yBranch} Q ${mx} ${yBranch} ${mx} ${yBranch - r} L ${mx} ${yMain}" />`;
    } else {
      wires += `<path d="M ${sw.splitX} ${yMain} L ${sw.splitX} ${yBranch} L ${sw.mixX} ${yBranch} L ${sw.mixX} ${yMain}" />`;
    }
    wires += `<text x="${sw.splitX + 42}" y="${yMain - 34}" fill="var(--muted)" font-size="10" font-weight="700">PATH A</text>`;
    wires += `<text x="${sw.splitX + 42}" y="${yBranch - 34}" fill="#38bdf8" font-size="10" font-weight="700">PATH B</text>`;
  }

  // Footswitch badge map per slot
  const fsBadges = new Map<number, string[]>();
  for (const fs of rig.footswitches) {
    if (fs.mode === "stomp" && fs.target_slot !== null) {
      const list = fsBadges.get(fs.target_slot) || [];
      list.push(`FS${fs.index + 1}`);
      fsBadges.set(fs.target_slot, list);
    }
  }

  // Preserve horizontal scroll offset across re-renders
  const scrollParent = container.parentElement;
  const prevScrollLeft = scrollParent ? scrollParent.scrollLeft : 0;

  container.innerHTML = "";
  const stage = document.createElement("div");
  stage.className = "chain-stage";
  stage.style.width = `${totalWidth}px`;
  stage.style.minWidth = `${totalWidth}px`;
  stage.style.height = `${height}px`;
  stage.innerHTML = `<svg class="chain-wires" viewBox="0 0 ${totalWidth} ${height}">${wires}</svg>`;

  // Build insertion gaps between/around occupied blocks so dragging a plugin anywhere between
  // two blocks (or before the first / after the last) inserts and shifts blocks to the right.
  interface InsertGap {
    x: number;
    y: number;
    insertAt: number;
    lane: number;
  }
  const insertGaps: InsertGap[] = [];
  const gapSeen = new Set<string>();
  const addGap = (x: number, y: number, insertAt: number, lane: number) => {
    const key = `${Math.round(x)}:${Math.round(y)}:${lane}`;
    if (!gapSeen.has(key)) {
      gapSeen.add(key);
      insertGaps.push({ x, y, insertAt, lane });
    }
  };
  for (const node of placed) {
    if (node.block && node.slotIndex >= 0) {
      addGap(node.x - colPitch / 2, node.y, node.slotIndex, node.lane);
      addGap(node.x + colPitch / 2, node.y, node.slotIndex + 1, node.lane);
    }
  }

  const dropBar = document.createElement("div");
  dropBar.className = "c-drop-bar";
  dropBar.hidden = true;
  stage.appendChild(dropBar);

  // Helper to attach right-click & touch long-press context menu on empty slots
  const attachEmptyContextMenu = (targetEl: HTMLElement, slotIdx: number, clickBtn: HTMLElement) => {
    if (!cb.onSlotContextMenu || slotIdx < 0) return;
    targetEl.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      e.stopPropagation();
      cb.onSlotContextMenu?.(slotIdx, targetEl);
    });
    let lpTimer: number | null = null;
    let lpFired = false;
    let lpX = 0;
    let lpY = 0;
    const cancelLp = () => {
      if (lpTimer !== null) {
        clearTimeout(lpTimer);
        lpTimer = null;
      }
    };
    clickBtn.addEventListener("pointerdown", (ev) => {
      if (ev.pointerType === "mouse" || ev.button !== 0) return;
      lpFired = false;
      lpX = ev.clientX;
      lpY = ev.clientY;
      cancelLp();
      lpTimer = window.setTimeout(() => {
        lpTimer = null;
        lpFired = true;
        cb.onSlotContextMenu?.(slotIdx, targetEl);
      }, 430);
    });
    clickBtn.addEventListener("pointermove", (ev) => {
      if (lpTimer !== null && Math.hypot(ev.clientX - lpX, ev.clientY - lpY) > 8) {
        cancelLp();
      }
    });
    clickBtn.addEventListener("pointerup", cancelLp);
    clickBtn.addEventListener("pointercancel", cancelLp);
    clickBtn.addEventListener(
      "click",
      (ev) => {
        if (lpFired) {
          lpFired = false;
          ev.preventDefault();
          ev.stopImmediatePropagation();
        }
      },
      true,
    );
  };

  // IN node
  stage.appendChild(makeIoNode("IN", inX, yMain, selected.kind === "in", () => cb.onSelect({ kind: "in" })));

  // Placed slot nodes
  for (const node of placed) {
    const slotIdx = node.slotIndex;
    const block = node.block;
    const isSel = selected.kind === "slot" && slotIdx >= 0 && selected.slot === slotIdx;

    if (!block) {
      if (slotIdx >= 0 && slots.length > 1) {
        const wrap = document.createElement("div");
        wrap.className = `c-node c-empty-wrap${isSel ? " selected" : ""}${node.lane === 1 ? " lane-b" : ""}`;
        wrap.dataset.slotIndex = String(slotIdx);
        wrap.dataset.emptySlot = "1";
        wrap.dataset.lane = String(node.lane);
        wrap.style.left = `${node.x}px`;
        wrap.style.top = `${node.y}px`;

        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = `c-empty-btn${isSel ? " selected" : ""}${node.lane === 1 ? " lane-b" : ""}`;
        btn.title = `Slot ${slotIdx + 1} (${node.lane === 1 ? "Path B" : "Path A"}) — Click to add block, right-click/hold for menu`;
        btn.textContent = "+";
        btn.addEventListener("click", () => cb.onEmptySlotClick(slotIdx, node.lane));
        attachEmptyContextMenu(wrap, slotIdx, btn);

        const delBtn = document.createElement("button");
        delBtn.type = "button";
        delBtn.className = "c-empty-del";
        delBtn.title = `Remove Slot ${slotIdx + 1}`;
        delBtn.setAttribute("aria-label", `Remove Slot ${slotIdx + 1}`);
        delBtn.textContent = "×";
        delBtn.addEventListener("pointerdown", (e) => e.stopPropagation());
        delBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          cb.onDeleteSlot(slotIdx);
        });

        wrap.appendChild(btn);
        wrap.appendChild(delBtn);
        stage.appendChild(wrap);
        continue;
      }

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `c-node c-empty${isSel ? " selected" : ""}${node.lane === 1 ? " lane-b" : ""}`;
      if (slotIdx >= 0) {
        btn.dataset.slotIndex = String(slotIdx);
        btn.dataset.emptySlot = "1";
      } else if (node.insertAt !== undefined) {
        btn.dataset.insertAt = String(node.insertAt);
      }
      btn.dataset.lane = String(node.lane);
      btn.style.left = `${node.x}px`;
      btn.style.top = `${node.y}px`;
      btn.title =
        slotIdx >= 0
          ? `Slot ${slotIdx + 1} (${node.lane === 1 ? "Path B" : "Path A"}) — Click to add block, right-click/hold for menu`
          : `Click to add block or drop here on ${node.lane === 1 ? "Path B" : "Path A"}`;
      btn.textContent = "+";
      btn.addEventListener("click", () => {
        if (slotIdx >= 0) {
          cb.onEmptySlotClick(slotIdx, node.lane);
        } else if (node.insertAt !== undefined) {
          cb.onInsertInSplit?.(node.insertAt, node.lane);
        }
      });
      attachEmptyContextMenu(btn, slotIdx, btn);
      stage.appendChild(btn);
      continue;
    }

    const displayCat = slotDisplayCategory(block);
    const accent = blockAccentColor(block.plugin_uid, displayCat, block.custom_color);
    const el = document.createElement("div");
    el.className = `c-node c-block${isSel ? " selected" : ""}${block.enabled ? "" : " bypassed"}`;
    el.dataset.slotIndex = String(slotIdx);
    el.dataset.lane = String(node.lane);
    el.style.left = `${node.x}px`;
    el.style.top = `${node.y}px`;
    const displayName = slotDisplayName(block);
    const hasCustomName = !!block.custom_name?.trim() && displayName !== block.name;
    const titleLabel = hasCustomName ? `${displayName} (${block.name})` : displayName;
    el.style.setProperty("--cat", accent);
    el.title = `Slot ${slotIdx + 1}: ${titleLabel} — Click to edit, click LED or double-click to bypass, drag to reorder`;

    const badges = fsBadges.get(slotIdx);
    const fmtLabel =
      block.plugin_uid === "builtin:split"
        ? "SPLIT"
        : block.plugin_uid === "builtin:mix"
          ? "MIX"
          : block.format === "builtin"
            ? "DSP"
            : block.format.toUpperCase();

    // NAM Quality (Lite / Full) badge
    let qualBadgeHtml = "";
    if (block.plugin_uid === "builtin:nam") {
      const qVal = block.params?.["5"] ?? 1.0;
      const isLite = qVal <= 0.5;
      qualBadgeHtml = `<span class="qual-badge ${isLite ? "lite" : "full"}">${isLite ? "LITE" : "FULL"}</span>`;
      el.title = `Slot ${slotIdx + 1}: ${titleLabel} (${isLite ? "Lite" : "Full"} NAM) — Click to edit, click LED or double-click to bypass, drag to reorder`;
    }

    // Signal Mixer A/B level & pan mini-indicator
    let mixMiniHtml = "";
    if (block.plugin_uid === "builtin:mix") {
      const pA = block.params?.["0"] ?? 48 / 54;
      const panA = block.params?.["1"] ?? 0.5;
      const pB = block.params?.["2"] ?? 48 / 54;
      const panB = block.params?.["3"] ?? 0.5;
      const invB = (block.params?.["4"] ?? 0) >= 0.5;
      const fmtPan = (v: number) => {
        const p = Math.round((v * 2 - 1) * 100);
        return p === 0 ? "C" : p < 0 ? `L${-p}` : `R${p}`;
      };
      const fmtDb = (v: number) => {
        const db = -48 + v * 54;
        return db <= -47.9 ? "MUTE" : `${db >= 0 ? "+" : ""}${db.toFixed(1)}dB`;
      };
      const wA = Math.round(Math.max(0, Math.min(1, pA)) * 100);
      const wB = Math.round(Math.max(0, Math.min(1, pB)) * 100);
      const panALbl = fmtPan(panA);
      const panBLbl = fmtPan(panB);
      el.title = `Slot ${slotIdx + 1}: Signal Mixer — Path A: ${fmtDb(pA)} (${panALbl}) · Path B: ${fmtDb(pB)} (${panBLbl}${invB ? ", Ø" : ""})`;
      mixMiniHtml = `
        <div class="mix-mini" aria-hidden="true">
          <div class="mix-mini-row">
            <span class="mix-lbl a">A</span>
            <span class="mix-bar"><span class="mix-fill a" style="width:${wA}%"></span></span>
            <span class="mix-pan">${panALbl}</span>
          </div>
          <div class="mix-mini-row">
            <span class="mix-lbl b">B</span>
            <span class="mix-bar"><span class="mix-fill b" style="width:${wB}%"></span></span>
            <span class="mix-pan">${panBLbl}${invB ? "Ø" : ""}</span>
          </div>
        </div>
      `;
    }

    const isRouting = block.plugin_uid === "builtin:split" || block.plugin_uid === "builtin:mix";
    const isLearningThisSlot =
      !isRouting &&
      options?.midiLearnTarget?.type === "quick_slot_footswitch" &&
      options?.midiLearnTarget?.slot === slotIdx;

    let fsCornerHtml = "";
    if (isLearningThisSlot) {
      fsCornerHtml = `<button type="button" class="fs-badge learning" data-fs-learn title="Listening for MIDI switch… Click to cancel">M…</button>`;
    } else if (badges && badges.length > 0) {
      if (showSlotBadges) {
        fsCornerHtml = `<span class="fs-badge assigned" title="Assigned to ${escapeHtml(badges.join(", "))} — right-click slot or open Assign / MIDI to change">${badges.join(" ")}</span>`;
      }
    } else if (!isRouting && cb.onQuickMidiLearn) {
      fsCornerHtml = `<button type="button" class="fs-badge learn-slot" data-fs-learn title="Click to MIDI Learn bypass footswitch">M</button>`;
    }

    el.innerHTML = `
      <div class="sq${mixMiniHtml ? " has-mix-mini" : ""}">
        ${blockGlyphSvg(block.plugin_uid, displayCat)}
        ${mixMiniHtml}
        ${showSlotBadges ? `<span class="fmt-badge ${block.format}">${fmtLabel}</span>` : ""}
        ${showSlotBadges ? qualBadgeHtml : ""}
        <button type="button" class="pwr-led ${block.enabled ? "on" : "off"}" data-pwr title="${block.enabled ? "Click to bypass" : "Click to enable"}"></button>
        ${fsCornerHtml}
      </div>
      <div class="b-name">${escapeHtml(displayName)}</div>
    `;

    // 1-click Power LED bypass toggle
    const pwrBtn = el.querySelector<HTMLButtonElement>("[data-pwr]")!;
    pwrBtn.addEventListener("pointerdown", (e) => e.stopPropagation());
    pwrBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      cb.onToggleBypass(slotIdx, !block.enabled);
    });

    // 1-click bottom-right corner MIDI Learn button (only rendered when unassigned or actively learning)
    const fsLearnBtn = el.querySelector<HTMLButtonElement>("[data-fs-learn]");
    if (fsLearnBtn) {
      fsLearnBtn.addEventListener("pointerdown", (e) => e.stopPropagation());
      fsLearnBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        cb.onQuickMidiLearn?.(slotIdx);
      });
    }

    // Right-click desktop context menu on occupied block
    el.addEventListener("contextmenu", (e) => {
      if (!cb.onSlotContextMenu) return;
      e.preventDefault();
      e.stopPropagation();
      cb.onSlotContextMenu(slotIdx, el);
    });

    // Pointer-event insert-between drag-and-drop + touch long-press context menu
    el.addEventListener("pointerdown", (downEv) => {
      if (downEv.button !== 0) return;
      downEv.preventDefault();

      const startX = downEv.clientX;
      const startY = downEv.clientY;
      const isTouchLike = downEv.pointerType !== "mouse";
      const isRoutingBlock = block.plugin_uid === "builtin:split" || block.plugin_uid === "builtin:mix";
      let dragging = false;
      let longPressFired = false;
      let longPressTimer: number | null = null;
      let ghost: HTMLElement | null = null;
      let hoveredEl: HTMLElement | null = null;
      let hoveredSlot: number | null = null;
      let hoveredLane: number | undefined = undefined;
      let hoveredInsert = false;

      const clearLongPress = () => {
        if (longPressTimer !== null) {
          clearTimeout(longPressTimer);
          longPressTimer = null;
        }
      };

      const clearHover = () => {
        hoveredEl?.classList.remove("drag-over");
        hoveredEl = null;
        hoveredSlot = null;
        hoveredLane = undefined;
        hoveredInsert = false;
        dropBar.hidden = true;
      };

      const cleanup = () => {
        clearLongPress();
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
        el.classList.remove("dragging-src");
        ghost?.remove();
        ghost = null;
        clearHover();
      };

      // Touch/pen hold-still opens the slot context menu above the block
      if (isTouchLike && cb.onSlotContextMenu) {
        longPressTimer = window.setTimeout(() => {
          longPressTimer = null;
          if (!dragging) {
            longPressFired = true;
            cleanup();
            cb.onSlotContextMenu?.(slotIdx, el);
          }
        }, 430);
      }

      const onMove = (moveEv: PointerEvent) => {
        if (longPressFired) return;
        const dist = Math.hypot(moveEv.clientX - startX, moveEv.clientY - startY);
        if (!dragging && dist > 7) {
          clearLongPress();
          dragging = true;
          el.classList.add("dragging-src");
          ghost = document.createElement("div");
          ghost.className = "drag-ghost";
          ghost.style.setProperty("--cat", accent);
          ghost.innerHTML = `${blockGlyphSvg(block.plugin_uid, displayCat)}<span>${escapeHtml(displayName)}</span>`;
          document.body.appendChild(ghost);
        }

        if (dragging && ghost) {
          ghost.style.left = `${moveEv.clientX}px`;
          ghost.style.top = `${moveEv.clientY}px`;

          // Gently auto-scroll the signal chain horizontally when dragging near viewport edges
          if (scrollParent && scrollParent.scrollWidth > scrollParent.clientWidth) {
            const sr = scrollParent.getBoundingClientRect();
            const edge = 44;
            if (moveEv.clientX < sr.left + edge) {
              scrollParent.scrollLeft -= 10;
            } else if (moveEv.clientX > sr.right - edge) {
              scrollParent.scrollLeft += 10;
            }
          }

          // 1. Check direct drop onto an empty "+" slot or virtual split "+" lane target first
          const hits = document.elementsFromPoint(moveEv.clientX, moveEv.clientY);
          let emptyTarget: HTMLElement | null = null;
          for (const h of hits) {
            const slotEl = (h as HTMLElement).closest?.<HTMLElement>("[data-empty-slot], [data-insert-at]");
            if (slotEl) {
              emptyTarget = slotEl;
              break;
            }
          }

          if (emptyTarget) {
            const isInsertTarget = emptyTarget.dataset.insertAt !== undefined;
            const targetIdx = isInsertTarget
              ? parseInt(emptyTarget.dataset.insertAt!, 10)
              : parseInt(emptyTarget.dataset.slotIndex!, 10);
            const targetLane = emptyTarget.dataset.lane !== undefined ? parseInt(emptyTarget.dataset.lane, 10) : 0;
            const canDrop = isInsertTarget
              ? !isRoutingBlock
              : targetIdx !== slotIdx || targetLane !== node.lane;
            if (canDrop) {
              if (hoveredEl !== emptyTarget) {
                clearHover();
                hoveredEl = emptyTarget;
                hoveredSlot = targetIdx;
                hoveredLane = targetLane;
                hoveredInsert = isInsertTarget;
                hoveredEl.classList.add("drag-over");
              }
              return;
            }
          }

          // 2. Otherwise snap to the nearest insertion gap between/around any plugins (insert & shift!)
          const stageRect = stage.getBoundingClientRect();
          const sx = moveEv.clientX - stageRect.left;
          const sy = moveEv.clientY - stageRect.top;
          let bestGap: InsertGap | null = null;
          let bestScore = Infinity;
          for (const gap of insertGaps) {
            if (isRoutingBlock && gap.lane === 1) continue;
            // Dropping immediately to the left or right of itself on the same lane is a no-op
            if (gap.lane === node.lane && (gap.insertAt === slotIdx || gap.insertAt === slotIdx + 1)) {
              continue;
            }
            const dx = Math.abs(sx - gap.x);
            const dy = Math.abs(sy - gap.y);
            if (dy <= 64 && dx <= colPitch * 0.72) {
              const score = dx + dy * 1.4;
              if (score < bestScore) {
                bestScore = score;
                bestGap = gap;
              }
            }
          }

          if (bestGap) {
            hoveredEl?.classList.remove("drag-over");
            hoveredEl = null;
            hoveredSlot = bestGap.insertAt;
            hoveredLane = bestGap.lane;
            hoveredInsert = true;
            dropBar.style.left = `${bestGap.x}px`;
            dropBar.style.top = `${bestGap.y}px`;
            dropBar.classList.toggle("lane-b", bestGap.lane === 1);
            dropBar.hidden = false;
          } else {
            clearHover();
          }
        }
      };

      const onCancel = () => cleanup();

      const onUp = () => {
        if (longPressFired) {
          longPressFired = false;
          return;
        }
        const dropTarget = hoveredSlot;
        const dropLane = hoveredLane;
        const dropInsert = hoveredInsert;
        const wasDragging = dragging;
        cleanup();

        if (wasDragging) {
          if (dropTarget !== null && (dropInsert || dropTarget !== slotIdx || dropLane !== node.lane)) {
            cb.onMoveSlot(slotIdx, dropTarget, dropLane, dropInsert);
          }
          return;
        }

        // Click / Double-Click cleanly across re-renders
        const now = performance.now();
        if (lastClickSlot === slotIdx && now - lastClickTime < 340) {
          lastClickSlot = null;
          lastClickTime = 0;
          cb.onToggleBypass(slotIdx, !block.enabled);
        } else {
          lastClickSlot = slotIdx;
          lastClickTime = now;
          cb.onSelect({ kind: "slot", slot: slotIdx });
        }
      };

      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onCancel);
    });

    stage.appendChild(el);
  }

  // "+ Slot" expander button right before OUT
  if (canAddMore && addSlotX > 0) {
    const addBtn = document.createElement("button");
    addBtn.type = "button";
    addBtn.className = "c-node c-add-slot";
    addBtn.style.left = `${addSlotX}px`;
    addBtn.style.top = `${yMain}px`;
    addBtn.title = `Add another slot to chain (${slots.length}/32)`;
    addBtn.textContent = "+ Slot";
    addBtn.addEventListener("click", () => cb.onAddSlot());
    stage.appendChild(addBtn);
  }

  // OUT node
  stage.appendChild(makeIoNode("OUT", outX, yMain, selected.kind === "out", () => cb.onSelect({ kind: "out" })));

  container.appendChild(stage);
  if (scrollParent) {
    scrollParent.scrollLeft = prevScrollLeft;
  }
}

function makeIoNode(label: string, xPx: number, y: number, selected: boolean, onClick: () => void): HTMLElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = `c-node c-io${selected ? " selected" : ""}`;
  btn.style.left = `${xPx}px`;
  btn.style.top = `${y}px`;
  btn.textContent = label;
  btn.addEventListener("click", onClick);
  return btn;
}
