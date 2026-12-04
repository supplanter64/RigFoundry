import { apiPost } from "./api/client";
import type { TunerReading } from "./types";

export class TunerOverlay {
  private el: HTMLElement | null = null;

  open() {
    if (this.el) return;
    apiPost("/api/audio/tuner", { active: true }).catch(() => {});
    const el = document.createElement("div");
    el.className = "tuner-overlay";
    el.innerHTML = `
      <div class="label-xs" style="font-size:13px">CHROMATIC TUNER (A = 440 Hz)</div>
      <div class="tuner-note" data-note>—</div>
      <div class="tuner-gauge">
        <div class="tuner-center"></div>
        <div class="tuner-needle" data-needle style="left:50%"></div>
      </div>
      <div style="display:flex;gap:24px;font-variant-numeric:tabular-nums;color:var(--muted);font-size:15px">
        <span data-cents>0.0 ¢</span>
        <span data-hz>— Hz</span>
      </div>
      <button type="button" class="btn primary" data-close style="margin-top:12px;padding:10px 24px">Close Tuner (Esc / T)</button>
    `;
    el.querySelector("[data-close]")?.addEventListener("click", () => this.close());
    el.addEventListener("click", (e) => {
      if (e.target === el) this.close();
    });
    document.body.appendChild(el);
    this.el = el;
  }

  close() {
    if (!this.el) return;
    this.el.remove();
    this.el = null;
    apiPost("/api/audio/tuner", { active: false }).catch(() => {});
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
    const needleEl = this.el.querySelector("[data-needle]") as HTMLElement;
    const centsEl = this.el.querySelector("[data-cents]") as HTMLElement;
    const hzEl = this.el.querySelector("[data-hz]") as HTMLElement;

    if (!reading.note_name || reading.confidence < 0.55) {
      noteEl.textContent = "—";
      noteEl.classList.remove("in-tune");
      needleEl.style.left = "50%";
      needleEl.classList.remove("in-tune");
      centsEl.textContent = "Pluck a string…";
      hzEl.textContent = "— Hz";
      return;
    }

    const inTune = Math.abs(reading.cents) <= 3.0;
    noteEl.textContent = `${reading.note_name}${reading.octave}`;
    noteEl.classList.toggle("in-tune", inTune);
    const pct = 50 + Math.max(-50, Math.min(50, reading.cents));
    needleEl.style.left = `${pct}%`;
    needleEl.classList.toggle("in-tune", inTune);
    const sign = reading.cents >= 0 ? "+" : "";
    centsEl.textContent = `${sign}${reading.cents.toFixed(1)} ¢`;
    hzEl.textContent = `${reading.frequency_hz.toFixed(1)} Hz`;
  }
}
