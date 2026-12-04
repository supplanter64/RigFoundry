# RigBuilder

A standalone guitar multi-effects rig host built with a **Rust** real-time audio core, **macOS AudioUnit (AU) & VST3** plugin hosting, a **Tauri v2** desktop UI, and an embedded **LAN web server** for iPad/phone remote control — taking visual and workflow inspiration from **HeadRush Control**.

## Highlights

- **Real-Time Rust Audio Engine (`rig-dsp` + `rig-audio`)**
  - Lock-free 12-slot signal chain supporting **Straight** and **Parallel Split / Mix** routings (`Middle Split 4-4/2-2`, `3-3/3-3`, `5-2/2-3`, `Immediate Dual 6/6`).
  - Zero allocations on the audio callback thread, 5 ms click-free bypass crossfades, input noise gate, per-slot Mix/Level/Phase/3-Band EQ strip, 4-band Global Parametric EQ, and soft-clip output guard.
  - Built-in **Chromatic YIN Tuner** and **10 built-in Rust DSP blocks** (Optical Comp, Tube Screamer, Clean Boost, Tube Amp / NAM, Partitioned FFT `.wav` IR Cab Loader, Tone Shaper EQ, Dimension Chorus, Tape Echo, Studio Plate Reverb, Volume Pedal).
- **AU & VST3 Plugin Hosting (`rig-plugins` + `rig-scan`)**
  - Crash-isolated out-of-process scanner (`rig-scan`) for `/Library/Audio/Plug-Ins/{Components,VST3}` and `~/Library/Audio/Plug-Ins/{Components,VST3}`.
  - Edit parameters inline with rotary SVG knobs / touch sliders (with parameter search & pinning) **and** open native floating macOS Cocoa plugin windows (`Open Plugin UI`) for AudioUnit plugins.
  - Full plugin state persistence (base64 binary AU/VST3 chunks saved inside `.rig.json`) plus factory preset switching.
- **HeadRush-Inspired Editor & Stage Performance Mode (`ui/`)**
  - **Dark**, **High-Contrast Stage**, and **Sunlight Outdoor** themes synced across desktop and LAN tablets.
  - 50-step coalescing **Undo / Redo** (`⌘Z` / `⇧⌘Z`) and 1-click **A/B Compare**.
  - **Rigs & Setlists** drawer, Export/Import `.rig.json`, **Tap Tempo**, and built-in **Test Guitar** signal generator for auditioning chains without an instrument plugged in.
  - **Performance Mode (`/perform`)** with giant rig readout, prev/next stepping (`←`/`→`), 6 LED-bar Stomp/Scene pads (`1`–`6`), full-screen Tuner (`T`), **MIDI Learn**, and a scannable **LAN QR code** for iPad/phone control over Wi-Fi.

## Quick Start

### 1. Run the Tauri Desktop App (Recommended — supports native AU plugin UI windows)

```sh
# Build the crash-isolated plugin scanner first
cargo build --bin rig-scan

# Launch the Tauri v2 desktop app in dev mode (also exposes LAN remote on port 8787)
npm --prefix ui exec tauri -- dev
```

Or run the compiled desktop binary directly after `npm --prefix ui run build && cargo build`:

```sh
./target/debug/rigbuilder-app
```

### 2. Run as a Standalone Web Server (Browser / iPad / Headless)

```sh
npm --prefix ui run build
cargo build --bin rig-scan --bin rig-server
./target/debug/rig-server
# Open http://localhost:8787 (Editor) or http://localhost:8787/perform (Performance Mode)
```

### 3. Run Automated Tests

```sh
cargo test --workspace
```

## Workspace Structure

```text
RigBuilder/
├── Cargo.toml                  # Rust workspace root
├── rust-toolchain.toml         # Pinned Rust 1.96 toolchain
├── crates/
│   ├── rig-core/               # Rig/Setlist/Scene/MIDI model, Undo/Redo history, JSON storage
│   ├── rig-dsp/                # Lock-free DSP graph, Chromatic Tuner, Global EQ, built-in blocks & IR loader
│   ├── rig-plugins/            # AU & VST3 host (rack) + crash-isolated rig-scan binary
│   ├── rig-audio/              # CoreAudio (cpal) duplex audio I/O + MIDI (midir)
│   └── rig-server/             # Embedded Axum HTTP/WS engine server + LAN QR generator
├── src-tauri/                  # Tauri v2 desktop shell & macOS main-thread plugin GUI bridge
└── ui/                         # Vite + TypeScript Editor (/) & Performance Mode (/perform)
```

## Keyboard Shortcuts

- `←` / `→`: Previous / Next Rig
- `T`: Toggle full-screen Chromatic Tuner
- `⌘Z` / `⇧⌘Z`: Undo / Redo (Editor)
- `1`–`6`: Trigger Footswitch / Scene pads (Performance Mode)
- `Shift + Drag` on knobs: Fine parameter adjustment; `Double-click`: Reset to default
