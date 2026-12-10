import { apiPost } from "./api/client";
import type { TunerReading } from "./types";

const MUTE_STORAGE_KEY = "rigbuilder.tunerMute";

export class TunerOverlay {
  private el: HTMLElement | null = null;
  private muted: boolean;

  constructor() {
    let saved = false;
    try {
      saved = localStorage.getItem(MUTE_STORAGE_KEY) === "1";
    } catch {
      saved = false;
    }
    this.muted = saved;
  }

  open() {
    if (this.el) return;
    apiPost("/api/audio/tuner", { active: true, mute: this.muted }).catch(() => {});
    this.mountOverlay();
  }

  private mountOverlay() {
    if (this.el) return;
    const el = document.createElement("div");
    el.className = "tuner-overlay";
    el.innerHTML = `
      <div class="label-xs" style="font-size:12px;letter-spacing:.08em">CHROMATIC TUNER · PRE-FX DRY INPUT · A = 440 Hz</div>
      <div class="tuner-note-row">
        <span class="tuner-arrow" data-flat>◀ ♭</span>
        <div class="tuner-note" data-note>—</div>
        <span class="tuner-arrow" data-sharp>♯ ▶</span>
      </div>
      <div class="tuner-gauge">
        <div class="tuner-tick" style="left:25%"></div>
        <div class="tuner-center"></div>
        <div class="tuner-tick" style="left:75%"></div>
        <div class="tuner-needle" data-needle style="left:50%"></div>
      </div>
      <div class="tuner-scale">
        <span>−50¢</span><span>−25¢</span><span>0¢</span><span>+25¢</span><span>+50¢</span>
      </div>
      <div style="display:flex;gap:24px;font-variant-numeric:tabular-nums;color:var(--muted);font-size:15px">
        <span data-cents>Pluck a string…</span>
        <span data-hz>— Hz</span>
      </div>
      <div style="display:flex;gap:12px;margin-top:10px;flex-wrap:wrap;justify-content:center">
        <button type="button" class="btn ${this.muted ? "warn-pill" : ""}" data-mute style="padding:10px 18px" title="Silently mute rig output while tuning">
          ${this.muted ? "🔇 Output Muted" : "🔊 Output Audible"}
        </button>
        <button type="button" class="btn primary" data-close style="padding:10px 24px">Close Tuner (Esc / T)</button>
      </div>
    `;
    const muteBtn = el.querySelector<HTMLButtonElement>("[data-mute]")!;
    muteBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      this.muted = !this.muted;
      try {
        localStorage.setItem(MUTE_STORAGE_KEY, this.muted ? "1" : "0");
      } catch {}
      muteBtn.classList.toggle("warn-pill", this.muted);
      muteBtn.textContent = this.muted ? "🔇 Output Muted" : "🔊 Output Audible";
      apiPost("/api/audio/tuner", { active: true, mute: this.muted }).catch(() => {});
    });
    el.querySelector("[data-close]")?.addEventListener("click", () => this.close());
    el.addEventListener("click", (e) => {
      if (e.target === el) this.close();
    });
    document.body.appendChild(el);
    this.el = el;
  }

  close() {
    if (!this.el) return;
    this.unmountOverlay();
    apiPost("/api/audio/tuner", { active: false, mute: this.muted }).catch(() => {});
  }

  private unmountOverlay() {
    if (!this.el) return;
    this.el.remove();
    this.el = null;
  }

  /** Sync overlay visibility from server state (e.g., toggled via MIDI or another LAN client). */
  syncFromServer(active: boolean) {
    if (active && !this.el) {
      this.mountOverlay();
    } else if (!active && this.el) {
      this.unmountOverlay();
    }
  }

  isOpen(): boolean {
    return this.el !== null;
  }

  toggle() {
    if (this.isOpen()) this.close();
    else this.open();
  }

  update(reading: TunerReading) {
    if (!this.el) return;
    const noteEl = this.el.querySelector("[data-note]") as HTMLElement;
    const flatEl = this.el.querySelector("[data-flat]") as HTMLElement;
    const sharpEl = this.el.querySelector("[data-sharp]") as HTMLElement;
    const needleEl = this.el.querySelector("[data-needle]") as HTMLElement;
    const centsEl = this.el.querySelector("[data-cents]") as HTMLElement;
    const hzEl = this.el.querySelector("[data-hz]") as HTMLElement;

    if (!reading.note_name || reading.confidence < 0.45) {
      noteEl.textContent = "—";
      noteEl.classList.remove("in-tune");
      flatEl.classList.remove("lit");
      sharpEl.classList.remove("lit");
      needleEl.style.left = "50%";
      needleEl.classList.remove("in-tune");
      centsEl.textContent = "Pluck a string…";
      hzEl.textContent = "— Hz";
      return;
    }

    const inTune = Math.abs(reading.cents) <= 3.0;
    const isFlat = !inTune && reading.cents < -3.0;
    const isSharp = !inTune && reading.cents > 3.0;
    noteEl.textContent = `${reading.note_name}${reading.octave}`;
    noteEl.classList.toggle("in-tune", inTune);
    flatEl.classList.toggle("lit", isFlat);
    sharpEl.classList.toggle("lit", isSharp);
    const pct = 50 + Math.max(-50, Math.min(50, reading.cents));
    needleEl.style.left = `${pct}%`;
    needleEl.classList.toggle("in-tune", inTune);
    const sign = reading.cents >= 0 ? "+" : "";
    centsEl.textContent = inTune ? `${sign}${reading.cents.toFixed(1)} ¢ · IN TUNE` : `${sign}${reading.cents.toFixed(1)} ¢`;
    hzEl.textContent = `${reading.frequency_hz.toFixed(1)} Hz`;
  }
}
