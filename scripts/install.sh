#!/usr/bin/env bash
# Install LanMesh on Linux or macOS.
#   ./install.sh --secret "same-secret-everywhere" [--coordinator] [--backend cpu|vulkan|cuda] [--llama-tag b7500]
# Every machine must run the SAME llama.cpp build (the RPC protocol is versioned).
set -euo pipefail

SECRET=""; COORD=""; BACKEND="auto"; TAG="latest"; DIR="${LANMESH_DIR:-$HOME/.lanmesh}"; SERVICE=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --secret) SECRET="$2"; shift 2 ;;
    --coordinator) COORD="--coordinator"; shift ;;
    --backend) BACKEND="$2"; shift 2 ;;
    --llama-tag) TAG="$2"; shift 2 ;;
    --dir) DIR="$2"; shift 2 ;;
    --no-service) SERVICE=0; shift ;;
    *) echo "unknown arg $1"; exit 1 ;;
  esac
done

HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$DIR/llama" "$DIR/models"
BIN=""
for c in "$HERE/lanmesh" "$HERE/../target/release/lanmesh"; do [[ -x "$c" ]] && BIN="$c" && break; done
[[ -n "$BIN" ]] || { echo "lanmesh binary not found (cargo build --release)"; exit 1; }
cp "$BIN" "$DIR/lanmesh"
echo "✓ lanmesh -> $DIR"

OS="$(uname -s)"; ARCH="$(uname -m)"
if [[ "$BACKEND" == "auto" ]]; then
  if [[ "$OS" == "Darwin" ]]; then BACKEND="metal"
  elif command -v nvidia-smi >/dev/null; then BACKEND="cuda"
  elif command -v vulkaninfo >/dev/null; then BACKEND="vulkan"
  else BACKEND="cpu"; fi
fi
echo "✓ backend: $BACKEND"

if [[ ! -x "$DIR/llama/llama-server" ]]; then
  case "$OS/$BACKEND/$ARCH" in
    Darwin/*/arm64)       PAT='-bin-macos-arm64\.tar\.gz$' ;;
    Linux/cuda/x86_64)    PAT='^llama-.*-bin-ubuntu-cuda-12[.0-9]*-x64\.tar\.gz$' ;;
    Linux/vulkan/x86_64)  PAT='^llama-.*-bin-ubuntu-vulkan-x64\.tar\.gz$' ;;
    Linux/vulkan/aarch64) PAT='^llama-.*-bin-ubuntu-vulkan-arm64\.tar\.gz$' ;;
    Linux/*/x86_64)       PAT='^llama-.*-bin-ubuntu-x64\.tar\.gz$' ;;
    Linux/*/aarch64)      PAT='^llama-.*-bin-ubuntu-arm64\.tar\.gz$' ;;
    *) PAT='' ;;
  esac
  if [[ -z "$PAT" ]]; then
    echo "! No prebuilt llama.cpp for $OS/$ARCH (e.g. Intel Macs). Build it once with the same tag as the other machines:"
    echo "    git clone --branch $TAG https://github.com/ggml-org/llama.cpp && cd llama.cpp"
    echo "    cmake -B build -DGGML_RPC=ON && cmake --build build --config Release -j"
    echo "    cp -a build/bin/. \"$DIR/llama/\" && echo $TAG > \"$DIR/llama/VERSION.txt\""
  else
    # GitHub "latest" can be a tag without binaries: pick the newest release that has our asset.
    if [[ "$TAG" == "latest" ]]; then API="https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30"
    else API="https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/$TAG"; fi
    PICK="$(curl -fsSL -H 'User-Agent: lanmesh-installer' "$API" | PAT="$PAT" python3 -c '
import sys, json, os, re
data = json.load(sys.stdin)
for r in (data if isinstance(data, list) else [data]):
    for a in r.get("assets", []):
        if re.search(os.environ["PAT"], a["name"]):
            print(r["tag_name"], a["browser_download_url"]); sys.exit(0)
sys.exit("no llama.cpp asset matches " + os.environ["PAT"])
')"
    REL_TAG="${PICK%% *}"; URL="${PICK#* }"
    TMP="$(mktemp -d)"
    echo "  downloading $URL"
    curl -fSL --progress-bar "$URL" -o "$TMP/llama.tgz"
    mkdir -p "$TMP/x" && tar xzf "$TMP/llama.tgz" -C "$TMP/x"
    # Keep symlinks (dylib/so versions); archives wrap everything in one top folder.
    SRC="$(dirname "$(find "$TMP/x" -name llama-server -type f | head -1)")"
    cp -a "$SRC/." "$DIR/llama/"
    echo "$REL_TAG" > "$DIR/llama/VERSION.txt"
    if [[ "$OS" == "Darwin" ]]; then xattr -dr com.apple.quarantine "$DIR/llama" 2>/dev/null || true; fi
    rm -rf "$TMP"
  fi
fi
[[ -x "$DIR/llama/llama-server" ]] || echo "! $DIR/llama/llama-server missing"
[[ -x "$DIR/llama/ggml-rpc-server" || -x "$DIR/llama/rpc-server" ]] || echo "! ggml-rpc-server missing (build llama.cpp with -DGGML_RPC=ON)"
echo "✓ llama.cpp $(cat "$DIR/llama/VERSION.txt" 2>/dev/null) in $DIR/llama"

if [[ ! -f "$DIR/lanmesh.toml" ]]; then
  "$DIR/lanmesh" init -c "$DIR/lanmesh.toml" $COORD >/dev/null
  if [[ -n "$SECRET" ]]; then
    sed -i.bak "s/^secret = \".*\"/secret = \"$SECRET\"/" "$DIR/lanmesh.toml" && rm -f "$DIR/lanmesh.toml.bak"
  fi
  echo "✓ config: $DIR/lanmesh.toml"
fi

if [[ "$SERVICE" == 1 ]]; then
  if [[ "$OS" == "Linux" ]] && command -v systemctl >/dev/null; then
    mkdir -p "$HOME/.config/systemd/user"
    cat > "$HOME/.config/systemd/user/lanmesh.service" <<EOF
[Unit]
Description=LanMesh distributed inference node
After=network-online.target

[Service]
WorkingDirectory=$DIR
ExecStart=$DIR/lanmesh run -c $DIR/lanmesh.toml
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
EOF
    systemctl --user daemon-reload
    systemctl --user enable --now lanmesh
    loginctl enable-linger "$USER" 2>/dev/null || true
    echo "✓ systemd user service 'lanmesh' started"
  elif [[ "$OS" == "Darwin" ]]; then
    PL="$HOME/Library/LaunchAgents/com.lanmesh.node.plist"
    cat > "$PL" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>com.lanmesh.node</string>
  <key>ProgramArguments</key><array><string>$DIR/lanmesh</string><string>run</string><string>-c</string><string>$DIR/lanmesh.toml</string></array>
  <key>WorkingDirectory</key><string>$DIR</string>
  <key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>$DIR/lanmesh.log</string><key>StandardErrorPath</key><string>$DIR/lanmesh.log</string>
</dict></plist>
EOF
    launchctl unload "$PL" 2>/dev/null || true
    launchctl load "$PL"
    echo "✓ launchd agent started (log: $DIR/lanmesh.log)"
  fi
fi
if [[ "$OS" == "Darwin" ]]; then IP="$(ipconfig getifaddr en0 || echo 127.0.0.1)"; else IP="$(hostname -I | awk '{print $1}')"; fi
echo "Dashboard: http://$IP:47811"
