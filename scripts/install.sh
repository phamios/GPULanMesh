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
  if [[ "$BACKEND" == "cuda" ]]; then
    cat <<EOF
! llama.cpp does not ship Linux CUDA binaries. Build them once (same commit on every machine):
    git clone https://github.com/ggml-org/llama.cpp && cd llama.cpp
    cmake -B build -DGGML_RPC=ON -DGGML_CUDA=ON && cmake --build build --config Release -j
    cp build/bin/llama-server build/bin/rpc-server build/bin/*.so* "$DIR/llama/" 2>/dev/null || true
EOF
  else
    case "$OS/$BACKEND/$ARCH" in
      Darwin/*/arm64) PAT='bin-macos-arm64\.(zip|tar\.gz)$' ;;
      Darwin/*) PAT='bin-macos-x64\.(zip|tar\.gz)$' ;;
      Linux/vulkan/*) PAT='bin-ubuntu-vulkan-x64\.(zip|tar\.gz)$' ;;
      Linux/*) PAT='bin-ubuntu-x64\.(zip|tar\.gz)$' ;;
    esac
    # "latest" may point at a tag without binaries: take the newest build that has our asset.
    if [[ "$TAG" == "latest" ]]; then
      API="https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30"
    else
      API="https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/$TAG"
    fi
    JSON="$(curl -fsSL -H 'User-Agent: lanmesh-installer' "$API")"
    PICK="$(printf '%s' "$JSON" | python3 -c "
import sys, json, re
rels = json.load(sys.stdin)
rels = rels if isinstance(rels, list) else [rels]
for r in rels:
    for a in r['assets']:
        if re.search(r'$PAT', a['name']):
            print(r['tag_name'], a['browser_download_url']); sys.exit()
sys.exit('no llama.cpp release has an asset matching $PAT')")"
    printf '%s\n' "${PICK%% *}" > "$DIR/llama/VERSION.txt"
    URL="${PICK#* }"
    TMP="$(mktemp -d)"
    echo "  downloading $URL"
    mkdir -p "$TMP/x"
    if [[ "$URL" == *.zip ]]; then
      curl -fsSL "$URL" -o "$TMP/llama.zip" && unzip -q "$TMP/llama.zip" -d "$TMP/x"
    else
      curl -fsSL "$URL" | tar -xz -C "$TMP/x"
    fi
    # Keep symlinks (versioned .so names) while flattening the archive's folders.
    find "$TMP/x" \( -type f -o -type l \) -exec cp -P {} "$DIR/llama/" \;
    chmod +x "$DIR/llama/"* || true
    rm -rf "$TMP"
  fi
fi
for b in llama-server rpc-server; do
  [[ -x "$DIR/llama/$b" ]] || echo "! $DIR/llama/$b missing (build llama.cpp with -DGGML_RPC=ON)"
done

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
