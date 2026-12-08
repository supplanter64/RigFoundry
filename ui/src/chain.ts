import { blockAccentColor, blockGlyphSvg } from "./icons";
import { escapeHtml } from "./knobs";
import type { Rig, SlotBlock } from "./types";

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

export function renderSignalChain(
  container: HTMLElement,
  rig: Rig,
  selected: ChainSelection,
  cb: ChainCallbacks,
  showMeters = true,
) {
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

  // IN node
  stage.appendChild(makeIoNode("IN", inX, yMain, selected.kind === "in", showMeters ? "chainInMeter" : null, () => cb.onSelect({ kind: "in" })));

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
        wrap.dataset.lane = String(node.lane);
        wrap.style.left = `${node.x}px`;
        wrap.style.top = `${node.y}px`;

        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = `c-empty-btn${isSel ? " selected" : ""}${node.lane === 1 ? " lane-b" : ""}`;
        btn.title = `Slot ${slotIdx + 1} (${node.lane === 1 ? "Path B" : "Path A"}) — Click to add block or drop here`;
        btn.textContent = "+";
        btn.addEventListener("click", () => cb.onEmptySlotClick(slotIdx, node.lane));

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
      } else if (node.insertAt !== undefined) {
        btn.dataset.insertAt = String(node.insertAt);
      }
      btn.dataset.lane = String(node.lane);
      btn.style.left = `${node.x}px`;
      btn.style.top = `${node.y}px`;
      btn.title =
        slotIdx >= 0
          ? `Slot ${slotIdx + 1} (${node.lane === 1 ? "Path B" : "Path A"}) — Click to add block or drop here`
          : `Click to add block or drop here on ${node.lane === 1 ? "Path B" : "Path A"}`;
      btn.textContent = "+";
      btn.addEventListener("click", () => {
        if (slotIdx >= 0) {
          cb.onEmptySlotClick(slotIdx, node.lane);
        } else if (node.insertAt !== undefined) {
          cb.onInsertInSplit?.(node.insertAt, node.lane);
        }
      });
      stage.appendChild(btn);
      continue;
    }

    const accent = blockAccentColor(block.plugin_uid, block.category);
    const el = document.createElement("div");
    el.className = `c-node c-block${isSel ? " selected" : ""}${block.enabled ? "" : " bypassed"}`;
    el.dataset.slotIndex = String(slotIdx);
    el.dataset.lane = String(node.lane);
    el.style.left = `${node.x}px`;
    el.style.top = `${node.y}px`;
    el.style.setProperty("--cat", accent);
    el.title = `Slot ${slotIdx + 1}: ${block.name} — Click to edit, click LED or double-click to bypass, drag to reorder`;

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
      el.title = `Slot ${slotIdx + 1}: ${block.name} (${isLite ? "Lite" : "Full"} NAM) — Click to edit, click LED or double-click to bypass, drag to reorder`;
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

    el.innerHTML = `
      <div class="sq${mixMiniHtml ? " has-mix-mini" : ""}">
        ${blockGlyphSvg(block.plugin_uid, block.category)}
        ${mixMiniHtml}
        <span class="fmt-badge ${block.format}">${fmtLabel}</span>
        ${qualBadgeHtml}
        <button type="button" class="pwr-led ${block.enabled ? "on" : "off"}" data-pwr title="${block.enabled ? "Click to bypass" : "Click to enable"}"></button>
        ${badges ? `<span class="fs-badge">${badges.join(" ")}</span>` : ""}
      </div>
      <div class="b-name">${escapeHtml(block.name)}</div>
    `;

    // 1-click Power LED bypass toggle
    const pwrBtn = el.querySelector<HTMLButtonElement>("[data-pwr]")!;
    pwrBtn.addEventListener("pointerdown", (e) => e.stopPropagation());
    pwrBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      cb.onToggleBypass(slotIdx, !block.enabled);
    });

    // Pointer-event drag-and-drop across all slots & Path A/B lanes
    el.addEventListener("pointerdown", (downEv) => {
      if (downEv.button !== 0) return;
      downEv.preventDefault();

      const startX = downEv.clientX;
      const startY = downEv.clientY;
      let dragging = false;
      let ghost: HTMLElement | null = null;
      let hoveredEl: HTMLElement | null = null;
      let hoveredSlot: number | null = null;
      let hoveredLane: number | undefined = undefined;
      let hoveredInsert = false;

      const clearHover = () => {
        hoveredEl?.classList.remove("drag-over");
        hoveredEl = null;
        hoveredSlot = null;
        hoveredLane = undefined;
        hoveredInsert = false;
      };

      const onMove = (moveEv: PointerEvent) => {
        const dist = Math.hypot(moveEv.clientX - startX, moveEv.clientY - startY);
        if (!dragging && dist > 7) {
          dragging = true;
          el.classList.add("dragging-src");
          ghost = document.createElement("div");
          ghost.className = "drag-ghost";
          ghost.style.setProperty("--cat", accent);
          ghost.innerHTML = `${blockGlyphSvg(block.plugin_uid, block.category)}<span>${escapeHtml(block.name)}</span>`;
          document.body.appendChild(ghost);
        }

        if (dragging && ghost) {
          ghost.style.left = `${moveEv.clientX}px`;
          ghost.style.top = `${moveEv.clientY}px`;

          const hits = document.elementsFromPoint(moveEv.clientX, moveEv.clientY);
          let targetNode: HTMLElement | null = null;
          for (const h of hits) {
            const slotEl = (h as HTMLElement).closest?.<HTMLElement>("[data-slot-index], [data-insert-at]");
            if (slotEl) {
              targetNode = slotEl;
              break;
            }
          }

          if (targetNode) {
            const isInsertTarget = targetNode.dataset.insertAt !== undefined;
            const targetIdx = isInsertTarget
              ? parseInt(targetNode.dataset.insertAt!, 10)
              : parseInt(targetNode.dataset.slotIndex!, 10);
            const targetLane = targetNode.dataset.lane !== undefined ? parseInt(targetNode.dataset.lane, 10) : 0;
            const isRoutingBlock = block.plugin_uid === "builtin:split" || block.plugin_uid === "builtin:mix";
            const canDrop = isInsertTarget
              ? !isRoutingBlock
              : targetIdx !== slotIdx || targetLane !== node.lane;
            if (canDrop) {
              if (hoveredEl !== targetNode) {
                clearHover();
                hoveredEl = targetNode;
                hoveredSlot = targetIdx;
                hoveredLane = targetLane;
                hoveredInsert = isInsertTarget;
                hoveredEl.classList.add("drag-over");
              }
            } else {
              clearHover();
            }
          } else {
            clearHover();
          }
        }
      };

      const cleanup = () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
        el.classList.remove("dragging-src");
        ghost?.remove();
        clearHover();
      };

      const onCancel = () => cleanup();

      const onUp = () => {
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
  stage.appendChild(makeIoNode("OUT", outX, yMain, selected.kind === "out", showMeters ? "chainOutMeter" : null, () => cb.onSelect({ kind: "out" })));

  container.appendChild(stage);
  if (scrollParent) {
    scrollParent.scrollLeft = prevScrollLeft;
  }
}

function makeIoNode(
  label: string,
  xPx: number,
  y: number,
  selected: boolean,
  meterId: string | null,
  onClick: () => void,
): HTMLElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = `c-node c-io${selected ? " selected" : ""}`;
  btn.style.left = `${xPx}px`;
  btn.style.top = `${y}px`;
  btn.innerHTML = meterId
    ? `<span class="c-io-lbl">${label}</span><span class="c-io-meter"><span class="c-io-meter-fill" id="${meterId}"></span></span>`
    : `<span class="c-io-lbl">${label}</span>`;
  btn.addEventListener("click", onClick);
  return btn;
}
