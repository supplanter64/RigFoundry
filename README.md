# RigBuilder

A standalone **macOS & Linux** guitar multi-effects rig host built with a **Rust** real-time audio core, **AU / VST3 / LV2** plugin hosting, a **Tauri v2** desktop UI, and an embedded **LAN web server** for iPad/phone remote control and cross-platform rig sync — taking visual and workflow inspiration from **HeadRush Control**.

## Highlights

- **Real-Time Rust Audio Engine (`rig-dsp` + `rig-audio`)**
  - Lock-free 12-slot signal chain supporting **Straight** and placeable **Signal Splitter / Signal Mixer** parallel paths (with drag-and-drop insertion between blocks).
  - Zero allocations on the audio callback thread, `x86_64` `FTZ | DAZ` denormal protection, 5 ms click-free bypass & rig crossfades, input noise gate, per-slot Mix/Level/Phase/3-Band EQ strip, Unity Match, 4-band Global Parametric EQ, stereo L/R gain-staging meters, and soft-clip output guard.
  - **Direct ALSA full-duplex backend on Linux** (`SCHED_FIFO`, `mlockall MCL_ONFAULT`, WirePlumber `ReserveDevice1` handoff, atomic xrun recovery — ~5.3 ms RT at `2×128 @ 48 kHz`) alongside CoreAudio/PipeWire via `cpal`.
  - Built-in **Chromatic YIN Tuner**, **12 built-in Rust DSP blocks** (Signal Splitter, Signal Mixer, Optical Comp, Tube Screamer, Clean Boost, Tube Amp / NAM, Partitioned FFT `.wav` IR Cab Loader, Tone Shaper EQ, Dimension Chorus, Tape Echo, Studio Plate Reverb, Volume Pedal), and a **Consolidated Local Capture Library** (`<data_dir>/{nam,irs}`).
- **AU, VST3 & LV2 Plugin Hosting (`rig-plugins` + `rig-scan`)**
  - Crash-isolated out-of-process scanner (`rig-scan`) for macOS AU/VST3, Linux native & `yabridge` VST3 (`~/.vst3`, `/usr/lib/vst3`, `<data_dir>/plugins/vst3`), and dynamic `liblilv-0` LV2 plugins (`~/.lv2`, `/usr/lib/lv2`, `<data_dir>/plugins/lv2`).
  - Lock-free VST3 GUI controller & push-based parameter sync (`Open Plugin UI` works on macOS Cocoa and Linux X11/XWayland without contending with the RT audio thread).
  - Full plugin state persistence (base64 binary AU/VST3 chunks and LV2 port states inside `.rig.json`), global **Block Presets**, cross-rig Copy/Paste, and factory preset switching.
- **Editor, Simple/Advanced UI & Stage Performance Mode (`ui/`)**
  - **Simple** and **Advanced** UI modes with independently customizable visibility profiles (plus **Dark**, **High-Contrast Stage**, and **Sunlight Outdoor** themes).
  - 50-step coalescing **Undo / Redo** (`⌘Z` / `⇧⌘Z`), 1-click **A/B Compare**, **DI Loop** recording/auditioning, and **Cross-Platform LAN Sync & Backup** with automatic UDP peer discovery (`:8788`).
  - **Performance Mode (`/perform`)** with giant rig readout, prev/next stepping (`←`/`→`), 6 LED-bar Stomp/Scene pads (`1`–`6`), full-screen Tuner (`T`), **MIDI Learn**, and a scannable **LAN QR code** for iPad/phone control over Wi-Fi.

## Quick Start (macOS)

### 1. Run the Tauri Desktop App (Recommended — supports native AU/VST3 plugin UI windows)

```sh
# Build the crash-isolated plugin scanner first
cargo build --bin rig-scan

# Launch the Tauri v2 desktop app in dev mode (also exposes LAN remote on port 8787)
npm --prefix ui exec tauri -- dev
```

Or run the compiled standalone desktop binary directly after `npm --prefix ui run build && cargo build --release --bin rigbuilder-app`:

```sh
./target/release/rigbuilder-app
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

## Linux Setup (Ubuntu 26.04 LTS & CachyOS / Arch)

RigBuilder runs as either a **headless `systemd --user` server** (`rigbuilder-server.service`, controlled from any browser/iPad) or a **native KDE/Wayland/X11 desktop app** (`rigbuilder-app`).

### Cross-Compile & Deploy from macOS

Build x86_64 Linux binaries inside Docker (reuses the cached `rigbuilder-ubuntu26-desktop` builder image unless `--rebuild-image` is passed) and deploy over SSH/rsync:

```sh
./scripts/deploy-linux.sh user@host
# Optional flags: --server-only, --no-deploy, --rebuild-image
```

The Ubuntu 26.04 binaries run cleanly on both **Ubuntu 26.04 LTS** and rolling **CachyOS / Arch** (`glibc >= 2.43`).

### 1. Real-Time Audio & Direct ALSA

For glitch-free `2×128 @ 48 kHz` (`~5.3 ms` round-trip), choose **`Direct ALSA: <Your Interface> [hw:...,0]`** in RigBuilder's Audio settings. RigBuilder automatically asks WirePlumber to release the card (`ReserveDevice1`), promotes its duplex thread to `SCHED_FIFO (rtprio=85)`, and locks active pages with `mlockall(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT)`.

- **CachyOS / Arch**: Install and enable `realtime-privileges` and add your user to the `realtime` and `audio` groups (`sudo pacman -S --needed realtime-privileges && sudo usermod -aG realtime,audio $USER`, then log out/in).
- **Ubuntu**: Ensure your user is in the `audio` group with `rtprio 95` and `memlock unlimited` in `/etc/security/limits.d/audio.conf` (also set directly in `rigbuilder-server.service`).
- **Exclusive hardware conflicts**: Stop any other exclusive ALSA host (for example, `sudo systemctl disable --now pipedald`) before starting `rigbuilder-server.service`.

### 2. Firewall Ports (LAN Remote & Automatic Sync Discovery)

On distros with `ufw` enabled by default (such as CachyOS), open TCP `8787` (Web UI, iPad remote, rig sync) and UDP `8788` (automatic LAN peer discovery):

```sh
sudo ufw allow 8787/tcp
sudo ufw allow 8788/udp
```

### 3. LV2 Plugins

RigBuilder dynamically loads `liblilv-0` at runtime when present — no compile-time dependency required:

- **Ubuntu**: `sudo apt install liblilv-0-0 guitarix-lv2` (or any LV2 packs)
- **CachyOS / Arch**: `sudo pacman -S --needed lilv guitarix`
- **macOS (optional)**: `brew install lilv`

Scanned paths: `~/.lv2`, `/usr/lib/lv2`, `/usr/local/lib/lv2`, and `<data_dir>/plugins/lv2`.

### 4. Windows VST3 Plugins via `yabridge` (Optional)

RigBuilder hosts native Linux VST3s (`~/.vst3`, `/usr/lib/vst3`) and bridged Windows VST3s via **yabridge** (tested live with `ValhallaSupermassive`, `TONEX`, `AmpliTube 5`, and `Deelay`):

```sh
# On CachyOS / Arch:
sudo pacman -S --needed yabridge yabridgectl
yabridgectl add "$HOME/.wine/drive_c/Program Files/Common Files/VST3"
yabridgectl sync
```

For lower memory usage and faster loading when running multiple Windows VST3s together, group them into a single shared `yabridge-host.exe` process by creating `yabridge.toml` in `~/.vst3/yabridge/yabridge.toml` (and `~/.wine/drive_c/Program Files/Common Files/VST3/yabridge.toml`):

```toml
["*"]
group = "rigbuilder"
```

- **Buffer size tip**: Use **`2×128`** (or `3×128`) at `48 kHz` when hosting `yabridge` plugins to give Wine IPC comfortable headroom.
- **Sync driver**: On Linux kernels 6.14+ (including CachyOS), `/dev/ntsync` is used automatically by Wine for lowest-overhead synchronization.

## Workspace Structure

```text
RigBuilder/
├── Cargo.toml                  # Rust workspace root
├── rust-toolchain.toml         # Pinned Rust toolchain
├── scripts/deploy-linux.sh     # Docker cross-compile & SSH/rsync Linux deploy script
├── crates/
│   ├── rig-core/               # Rig/Setlist/Scene/MIDI/UI-profile model, Undo/Redo, JSON storage
│   ├── rig-dsp/                # Lock-free DSP graph, Chromatic Tuner, Global EQ, built-in blocks, NAM & IR loader
│   ├── rig-plugins/            # AU, VST3 (rack) & LV2 (liblilv) host + crash-isolated rig-scan binary
│   ├── rig-audio/              # Direct ALSA duplex (Linux) + CoreAudio/PipeWire (cpal) + MIDI (midir)
│   └── rig-server/             # Embedded Axum HTTP/WS server, LAN QR, cross-platform sync & UDP peer discovery
├── src-tauri/                  # Tauri v2 desktop shell & macOS main-thread plugin GUI bridge
└── ui/                         # Vite + TypeScript Editor (/) & Performance Mode (/perform)
```

## Keyboard Shortcuts

- `←` / `→`: Previous / Next Rig
- `T`: Toggle full-screen Chromatic Tuner
- `⌘Z` / `⇧⌘Z` (or `Ctrl+Z` / `Ctrl+Shift+Z`): Undo / Redo (Editor)
- `⌘C` / `⌘V` / `⇧⌘V` / `⌘D`: Copy / Paste / Paste After / Duplicate selected slot
- `1`–`6`: Trigger Footswitch / Scene pads (Performance Mode)
- `Shift + Drag` on knobs: Fine parameter adjustment; `Double-click`: Reset to default
