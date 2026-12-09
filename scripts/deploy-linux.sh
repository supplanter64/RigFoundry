#!/usr/bin/env bash
# Build RigBuilder for Ubuntu 26.04 LTS (x86_64, Intel N97 AVX2+FMA) inside a native-speed
# Ubuntu 26.04 Docker container (cross-compiling to x86_64-unknown-linux-gnu with zero QEMU!)
# and deploy standalone binaries + UI to a remote Linux machine over SSH/rsync.
#
# Usage:
#   ./scripts/deploy-linux.sh [user@host] [--server-only] [--no-deploy]
#
# Examples:
#   ./scripts/deploy-linux.sh james@192.168.4.65 --server-only
#   ./scripts/deploy-linux.sh james@192.168.4.65
#   ./scripts/deploy-linux.sh --no-deploy

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_HOST="james@192.168.4.65"
REMOTE_DIR="RigBuilder"
SERVER_ONLY=0
NO_DEPLOY=0
REBUILD_IMAGE=0
TARGET_TRIPLE="x86_64-unknown-linux-gnu"
CPU_FLAGS="${RIGBUILDER_LINUX_RUSTFLAGS:--C target-cpu=x86-64-v3}"

for arg in "$@"; do
  case "$arg" in
    --server-only) SERVER_ONLY=1 ;;
    --no-deploy) NO_DEPLOY=1 ;;
    --rebuild-image) REBUILD_IMAGE=1 ;;
    --help|-h)
      sed -n '2,13p' "$0"
      exit 0
      ;;
    *) TARGET_HOST="$arg" ;;
  esac
done

if ! docker info >/dev/null 2>&1; then
  echo "Error: Docker daemon is not running. Start Docker Desktop on this Mac and re-run." >&2
  exit 1
fi

DOCKER_TARGET="desktop"
IMAGE_NAME="rigbuilder-ubuntu26-desktop"
if [ "$SERVER_ONLY" -eq 1 ]; then
  DOCKER_TARGET="server"
  IMAGE_NAME="rigbuilder-ubuntu26-server"
fi

echo "==> 1/4 Building Web UI locally (ui/dist)..."
npm --prefix "$ROOT_DIR/ui" run build

echo "==> 2/4 Ensuring Ubuntu 26.04 builder image ($IMAGE_NAME, target=$DOCKER_TARGET)..."
if [ "$REBUILD_IMAGE" -eq 1 ] || ! docker image inspect "$IMAGE_NAME" >/dev/null 2>&1; then
  docker build \
    --target "$DOCKER_TARGET" \
    -t "$IMAGE_NAME" \
    -f "$ROOT_DIR/docker/Dockerfile.ubuntu26" \
    "$ROOT_DIR/docker"
else
  echo "    Using existing $IMAGE_NAME image (pass --rebuild-image to rebuild)"
fi

OUT_DIR="$ROOT_DIR/dist-linux"
mkdir -p "$OUT_DIR"

BINS_CMD="cargo build --release --target $TARGET_TRIPLE --bin rig-server --bin rig-scan"
COPY_CMD="cp /target/$TARGET_TRIPLE/release/rig-server /target/$TARGET_TRIPLE/release/rig-scan /src/dist-linux/"
if [ "$SERVER_ONLY" -eq 0 ]; then
  # tauri-build requires the sidecar binary at src-tauri/binaries/rig-scan-<target-triple>
  BINS_CMD="$BINS_CMD && mkdir -p /src/src-tauri/binaries && cp /target/$TARGET_TRIPLE/release/rig-scan /src/src-tauri/binaries/rig-scan-$TARGET_TRIPLE && cargo build --release --target $TARGET_TRIPLE --bin rigbuilder-app"
  COPY_CMD="cp /target/$TARGET_TRIPLE/release/rig-server /target/$TARGET_TRIPLE/release/rig-scan /target/$TARGET_TRIPLE/release/rigbuilder-app /src/dist-linux/"
fi

echo "==> 3/4 Cross-compiling Linux x86_64 release binaries ($CPU_FLAGS)..."
mkdir -p "$HOME/.cargo/registry"
docker run --rm \
  -v "$ROOT_DIR:/src" \
  -v "$HOME/.cargo/registry:/usr/local/cargo/registry" \
  -v "rigbuilder-linux-target:/target" \
  -e CARGO_TARGET_DIR=/target \
  -e CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="$CPU_FLAGS" \
  -w /src \
  "$IMAGE_NAME" \
  bash -c "$BINS_CMD && $COPY_CMD"

# Write convenient Linux launcher scripts alongside deployed binaries
cat > "$OUT_DIR/start-server.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
export RIGBUILDER_UI_DIR="$DIR/ui/dist"
exec "$DIR/rig-server" "$@"
EOF
chmod +x "$OUT_DIR/start-server.sh"

if [ "$SERVER_ONLY" -eq 0 ]; then
  cp "$ROOT_DIR/src-tauri/icons/icon.png" "$OUT_DIR/rigbuilder.png"
  cat > "$OUT_DIR/start-desktop.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
export RIGBUILDER_UI_DIR="$DIR/ui/dist"
# If the headless rig-server (or systemd user service) is holding port 8787, stop it cleanly before opening the desktop app
if command -v systemctl >/dev/null 2>&1; then
  systemctl --user stop rigbuilder-server.service >/dev/null 2>&1 || true
fi
if pgrep -x rig-server >/dev/null 2>&1; then
  pkill -x rig-server 2>/dev/null || true
  sleep 0.3
fi
# WebKit2GTK on Wayland/KDE works most reliably with dmabuf renderer disabled on Intel iGPUs if blank
export WEBKIT_DISABLE_DMABUF_RENDERER="${WEBKIT_DISABLE_DMABUF_RENDERER:-1}"
exec "$DIR/rigbuilder-app" "$@"
EOF
  chmod +x "$OUT_DIR/start-desktop.sh"
fi

if [ "$NO_DEPLOY" -eq 1 ]; then
  echo "==> Built Linux x86_64 binaries in $OUT_DIR (skipping deploy)."
  file "$OUT_DIR/rig-server" "$OUT_DIR/rig-scan" 2>/dev/null || true
  ls -lh "$OUT_DIR"
  exit 0
fi

echo "==> 4/4 Deploying to $TARGET_HOST:~/$REMOTE_DIR ..."
ssh "$TARGET_HOST" "mkdir -p ~/$REMOTE_DIR/ui/dist"
rsync -avz --progress "$OUT_DIR/" "$TARGET_HOST:~/$REMOTE_DIR/"
rsync -avz --delete "$ROOT_DIR/ui/dist/" "$TARGET_HOST:~/$REMOTE_DIR/ui/dist/"

echo "==> Installing systemd --user service (~/.config/systemd/user/rigbuilder-server.service)..."
ssh "$TARGET_HOST" "bash -s" -- "$REMOTE_DIR" <<'REMOTE_SVC_EOF'
set -euo pipefail
REMOTE_DIR="$1"
APP_DIR="$HOME/$REMOTE_DIR"
mkdir -p "$HOME/.config/systemd/user"
cat > "$HOME/.config/systemd/user/rigbuilder-server.service" <<EOF
[Unit]
Description=RigBuilder Headless Guitar Rig & NAM Server
After=pipewire.service pipewire-pulse.service wireplumber.service graphical-session.target
Wants=pipewire.service

[Service]
Type=simple
Environment=RIGBUILDER_UI_DIR=$APP_DIR/ui/dist
Environment=DISPLAY=:0
ExecStart=$APP_DIR/rig-server
Restart=on-abnormal
RestartForceExitStatus=42
RestartSec=1
LimitRTPRIO=95
LimitMEMLOCK=infinity
Nice=-9

[Install]
WantedBy=default.target
EOF
if command -v systemctl >/dev/null 2>&1; then
  systemctl --user daemon-reload || true
  systemctl --user enable rigbuilder-server.service >/dev/null 2>&1 || true
fi
REMOTE_SVC_EOF

if [ "$SERVER_ONLY" -eq 0 ]; then
  echo "==> Installing KDE/XDG desktop launcher (~/.local/share/applications/rigbuilder.desktop)..."
  ssh "$TARGET_HOST" "bash -s" -- "$REMOTE_DIR" <<'REMOTE_EOF'
set -euo pipefail
REMOTE_DIR="$1"
APP_DIR="$HOME/$REMOTE_DIR"
mkdir -p "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/256x256/apps"
cp "$APP_DIR/rigbuilder.png" "$HOME/.local/share/icons/hicolor/256x256/apps/rigbuilder.png"
cat > "$HOME/.local/share/applications/rigbuilder.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=RigBuilder
GenericName=Guitar Rig & NAM Host
Comment=Standalone multi-effects guitar rig, NAM capture, IR & VST3 host
Exec=$APP_DIR/start-desktop.sh
Icon=$APP_DIR/rigbuilder.png
Terminal=false
Categories=AudioVideo;Audio;Music;
Keywords=guitar;amp;nam;vst3;effects;rig;
StartupWMClass=rigbuilder-app
EOF
chmod 644 "$HOME/.local/share/applications/rigbuilder.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$HOME/.local/share/applications" || true
command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
REMOTE_EOF
fi

echo ""
echo "Deployed to $TARGET_HOST:~/$REMOTE_DIR"
echo "  Headless server (browser UI): ssh $TARGET_HOST '~/$REMOTE_DIR/start-server.sh'"
if [ "$SERVER_ONLY" -eq 0 ]; then
  echo "  KDE desktop app:              ~/$REMOTE_DIR/start-desktop.sh (or launch 'RigBuilder' from KDE menu)"
fi
