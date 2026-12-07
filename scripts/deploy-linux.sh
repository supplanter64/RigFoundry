#!/usr/bin/env bash
# Build RigBuilder for Ubuntu 26.04 LTS (x86_64, Intel N97 AVX2+FMA) inside Docker
# and deploy standalone binaries + UI to a remote Linux machine over SSH/rsync.
#
# Usage:
#   ./scripts/deploy-linux.sh [user@host] [--server-only] [--no-deploy]
#
# Examples:
#   ./scripts/deploy-linux.sh james@192.168.4.65
#   ./scripts/deploy-linux.sh james@192.168.4.65 --server-only
#   ./scripts/deploy-linux.sh --no-deploy

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_HOST="james@192.168.4.65"
REMOTE_DIR="RigBuilder"
SERVER_ONLY=0
NO_DEPLOY=0
IMAGE_NAME="rigbuilder-ubuntu26-builder"
CPU_FLAGS="${RIGBUILDER_LINUX_RUSTFLAGS:--C target-cpu=x86-64-v3}"

for arg in "$@"; do
  case "$arg" in
    --server-only) SERVER_ONLY=1 ;;
    --no-deploy) NO_DEPLOY=1 ;;
    --help|-h)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *) TARGET_HOST="$arg" ;;
  esac
done

if ! docker info >/dev/null 2>&1; then
  echo "Error: Docker daemon is not running. Start Docker Desktop on this Mac and re-run." >&2
  exit 1
fi

echo "==> 1/4 Building Web UI locally (ui/dist)..."
npm --prefix "$ROOT_DIR/ui" run build

echo "==> 2/4 Ensuring Ubuntu 26.04 x86_64 builder image ($IMAGE_NAME)..."
docker build --platform linux/amd64 \
  -t "$IMAGE_NAME" \
  -f "$ROOT_DIR/docker/Dockerfile.ubuntu26" \
  "$ROOT_DIR/docker"

OUT_DIR="$ROOT_DIR/dist-linux"
mkdir -p "$OUT_DIR"

BINS_CMD="cargo build --release --bin rig-server --bin rig-scan"
COPY_CMD="cp /target/release/rig-server /target/release/rig-scan /src/dist-linux/"
if [ "$SERVER_ONLY" -eq 0 ]; then
  BINS_CMD="$BINS_CMD --bin rigbuilder-app"
  COPY_CMD="cp /target/release/rig-server /target/release/rig-scan /target/release/rigbuilder-app /src/dist-linux/"
fi

echo "==> 3/4 Compiling Linux release binaries ($CPU_FLAGS)..."
docker run --rm --platform linux/amd64 \
  -v "$ROOT_DIR:/src" \
  -v "rigbuilder-linux-cargo:/usr/local/cargo/registry" \
  -v "rigbuilder-linux-target:/target" \
  -e CARGO_TARGET_DIR=/target \
  -e RUSTFLAGS="$CPU_FLAGS" \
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
  cat > "$OUT_DIR/start-desktop.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
export RIGBUILDER_UI_DIR="$DIR/ui/dist"
# WebKit2GTK on Wayland/KDE works most reliably with dmabuf renderer disabled on Intel iGPUs if blank
export WEBKIT_DISABLE_DMABUF_RENDERER="${WEBKIT_DISABLE_DMABUF_RENDERER:-1}"
exec "$DIR/rigbuilder-app" "$@"
EOF
  chmod +x "$OUT_DIR/start-desktop.sh"
fi

if [ "$NO_DEPLOY" -eq 1 ]; then
  echo "==> Built Linux binaries in $OUT_DIR (skipping deploy)."
  ls -lh "$OUT_DIR"
  exit 0
fi

echo "==> 4/4 Deploying to $TARGET_HOST:~/$REMOTE_DIR ..."
ssh "$TARGET_HOST" "mkdir -p ~/$REMOTE_DIR/ui/dist"
rsync -avz --progress "$OUT_DIR/" "$TARGET_HOST:~/$REMOTE_DIR/"
rsync -avz --delete "$ROOT_DIR/ui/dist/" "$TARGET_HOST:~/$REMOTE_DIR/ui/dist/"

echo ""
echo "Deployed to $TARGET_HOST:~/$REMOTE_DIR"
echo "  Headless server (browser UI): ssh $TARGET_HOST '~/$REMOTE_DIR/start-server.sh'"
if [ "$SERVER_ONLY" -eq 0 ]; then
  echo "  KDE desktop app:              ~/$REMOTE_DIR/start-desktop.sh (run in KDE session)"
fi
