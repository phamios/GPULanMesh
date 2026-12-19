#!/usr/bin/env bash
# Build ready-to-send installer packages for macOS and Windows.
#   LANMESH_SECRET="..." ./scripts/package.sh
# Output: dist/LanMesh-macOS.zip, dist/LanMesh-Windows.zip  (dist/ is git-ignored: the secret never enters the repo)
set -euo pipefail
cd "$(dirname "$0")/.."
SECRET="${LANMESH_SECRET:?set LANMESH_SECRET}"
export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin
cargo build --release --target x86_64-pc-windows-gnu

# Pin ONE llama.cpp build for every machine (RPC protocol is versioned): newest numbered
# release that ships all the binaries our installers use. Override with LLAMA_TAG=bNNNN.
LLAMA_TAG="${LLAMA_TAG:-$(curl -fsSL -H 'User-Agent: lanmesh-packager' \
  "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30" | python3 -c '
import sys, json, re
need = [r"-bin-macos-arm64\.tar\.gz$", r"-bin-win-cpu-x64\.zip$", r"-bin-win-cuda-12.*-x64\.zip$",
        r"-bin-win-vulkan-x64\.zip$", r"-bin-ubuntu-x64\.tar\.gz$"]
for r in json.load(sys.stdin):
    names = [a["name"] for a in r["assets"]]
    if all(any(re.search(p, n) for n in names) for p in need):
        print(r["tag_name"]); break
')}"
[[ -n "$LLAMA_TAG" ]] || { echo "could not resolve a llama.cpp release"; exit 1; }
echo "llama.cpp pinned to $LLAMA_TAG"

rm -rf dist && mkdir -p dist/LanMesh-macOS dist/LanMesh-Windows

# --- macOS (universal: Apple Silicon + Intel) ---
M=dist/LanMesh-macOS
lipo -create -output "$M/lanmesh" \
  target/aarch64-apple-darwin/release/lanmesh target/x86_64-apple-darwin/release/lanmesh
codesign -s - -f "$M/lanmesh" 2>/dev/null || true
cp scripts/install.sh packaging/macos/*.command README.md README.vi.md "$M/"
printf '%s\n' "$SECRET" > "$M/cluster-secret.txt"
printf '%s\n' "$LLAMA_TAG" > "$M/llama-tag.txt"
osacompile -o "$M/LanMesh Dashboard.app" -e 'open location "http://localhost:47811"'
chmod +x "$M/lanmesh" "$M/install.sh" "$M"/*.command
cat > "$M/HUONG-DAN.txt" <<'TXT'
LanMesh cho macOS
1. Bam dup "Install LanMesh.command".
   Neu macOS chan ("khong xac minh duoc nha phat trien"): chuot phai > Open > Open.
2. Khi macOS hoi cho phep ket noi mang den: chon Allow.
3. Dashboard: mo app "LanMesh Dashboard" (trong ~/Applications) hoac http://localhost:47811
Go cai dat: bam dup "Uninstall LanMesh.command".
TXT
(cd dist && ditto -c -k --norsrc --keepParent LanMesh-macOS LanMesh-macOS.zip)

# --- Windows ---
W=dist/LanMesh-Windows
cp target/x86_64-pc-windows-gnu/release/lanmesh.exe scripts/install-windows.ps1 packaging/windows/* README.md README.vi.md "$W/"
printf '%s\r\n' "$SECRET" > "$W/cluster-secret.txt"
printf '%s\r\n' "$LLAMA_TAG" > "$W/llama-tag.txt"
printf '%s\r\n' \
  "LanMesh cho Windows 10/11" \
  "1. Giai nen toan bo file zip (khong chay truc tiep trong zip)." \
  "2. May chu Xeon: bam dup 'Install LanMesh (may chu Xeon).bat'" \
  "   Cac may khac: bam dup 'Install LanMesh (may tram).bat'" \
  "   Chon Yes khi Windows hoi quyen Administrator." \
  "   Neu SmartScreen hien canh bao: More info > Run anyway." \
  "3. Dashboard: shortcut 'LanMesh Dashboard' tren Desktop, hoac http://localhost:47811" \
  "4. May chu: chep file GGUF vao C:\\ProgramData\\LanMesh\\models va sua [[models]].path" \
  "   trong C:\\ProgramData\\LanMesh\\lanmesh.toml, roi bam 'Re-plan & restart' tren dashboard." \
  "Go cai dat: 'Uninstall LanMesh.bat'." > "$W/HUONG-DAN.txt"
(cd dist && rm -f LanMesh-Windows.zip && zip -qr LanMesh-Windows.zip LanMesh-Windows)

ls -lh dist/*.zip
