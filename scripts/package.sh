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

# --- macOS: one self-contained menu bar app (universal: Apple Silicon + Intel) ---
M=dist/LanMesh-macOS
LANMESH_SECRET="$SECRET" LLAMA_TAG="$LLAMA_TAG" SKIP_CARGO=1 ./scripts/build-macos-app.sh "$M"
cat > "$M/HUONG-DAN.txt" <<'TXT'
LanMesh cho macOS (13 Ventura tro len)
1. Keo "LanMesh.app" vao thu muc Applications, roi bam dup de mo.
2. Lan dau macOS se chan vi app chua duoc Apple xac minh:
   - macOS 15 tro len: mo System Settings > Privacy & Security, keo xuong, bam "Open Anyway".
   - macOS 13-14: chuot phai vao LanMesh.app > Open > Open.
   (Hoac chay trong Terminal: xattr -dr com.apple.quarantine /Applications/LanMesh.app)
3. Khi macOS hoi cho phep ket noi mang / tim thiet bi trong mang cuc bo: chon Allow.
4. LanMesh chay tren thanh menu (bieu tuong mang luoi o goc tren ben phai):
   Mo Dashboard, sao chep lenh cho Claude Code, bat/tat chia se CPU/GPU, mo cung macOS.
Mac Intel: van dung duoc AI cua ca mang LAN, nhung khong chia se tai nguyen (llama.cpp chi co ban Apple Silicon).
Go cai dat: Thoat LanMesh tren menu, keo LanMesh.app vao Thung rac, xoa thu muc ~/.lanmesh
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
  "   trong C:\\ProgramData\\LanMesh\\lanmesh.toml, roi khoi dong lai LanMesh" \
  "   (PowerShell Admin: Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh)." \
  "Go cai dat: 'Uninstall LanMesh.bat'." > "$W/HUONG-DAN.txt"
(cd dist && rm -f LanMesh-Windows.zip && zip -qr LanMesh-Windows.zip LanMesh-Windows)

ls -lh dist/*.zip
