#!/usr/bin/env bash
# Build LanMesh.app: a self-contained menu bar app (node + llama.cpp + cluster secret).
#   LANMESH_SECRET="..." [LLAMA_TAG=bNNNN] ./scripts/build-macos-app.sh [out_dir]
# Output: <out_dir>/LanMesh.app (default dist/). The secret goes into the bundle only, never the repo.
set -euo pipefail
cd "$(dirname "$0")/.."
SECRET="${LANMESH_SECRET:?set LANMESH_SECRET}"
LLAMA_TAG="${LLAMA_TAG:?set LLAMA_TAG (e.g. b13494): every machine must run the same llama.cpp build}"
OUT="${1:-dist}"
export PATH="$HOME/.cargo/bin:$PATH"
SRC=packaging/macos/app
VERSION="$(grep -m1 '^version' crates/lanmesh/Cargo.toml | cut -d'"' -f2)"

# 1. node binary (universal)
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  [[ -f target/$t/release/lanmesh && "${SKIP_CARGO:-}" == 1 ]] || cargo build -q --release --target "$t"
done

# 2. llama.cpp for Apple Silicon (no Intel build is published; Intel Macs use the mesh without sharing)
CACHE="target/llama-cache/$LLAMA_TAG"
if [[ ! -x "$CACHE/llama-server" ]]; then
  URL="https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_TAG/llama-$LLAMA_TAG-bin-macos-arm64.tar.gz"
  echo "downloading $URL"
  rm -rf "$CACHE" "$CACHE.x" && mkdir -p "$CACHE" "$CACHE.x"
  curl -fSL --progress-bar "$URL" | tar -xz -C "$CACHE.x"
  cp -a "$(dirname "$(find "$CACHE.x" -name llama-server -type f | head -1)")/." "$CACHE/"
  rm -rf "$CACHE.x"
fi

# 3. assemble the bundle
APP="$OUT/LanMesh.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/llama"
sed "s/__VERSION__/$VERSION/g" "$SRC/Info.plist" > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
for arch in arm64 x86_64; do
  swiftc -O -swift-version 5 -target "$arch-apple-macos13.0" "$SRC/main.swift" -o "$TMP/LanMesh-$arch"
done
lipo -create -output "$APP/Contents/MacOS/LanMesh" "$TMP/LanMesh-arm64" "$TMP/LanMesh-x86_64"
lipo -create -output "$APP/Contents/MacOS/lanmesh-node" \
  target/aarch64-apple-darwin/release/lanmesh target/x86_64-apple-darwin/release/lanmesh

# Only what the node runs: llama-server, ggml-rpc-server and their dylibs (symlinks kept).
L="$APP/Contents/Resources/llama"
cp "$CACHE"/llama-server "$CACHE"/ggml-rpc-server "$L/"
need=(llama-server ggml-rpc-server); seen=" "
while ((${#need[@]})); do
  f="${need[0]}"; need=("${need[@]:1}")
  for dep in $(otool -L "$CACHE/$f" | awk '/@rpath\//{sub("@rpath/","",$1); print $1}'); do
    [[ "$seen" == *" $dep "* ]] && continue
    seen+="$dep "; need+=("$dep")
    cp -a "$CACHE/$dep" "$L/"                                   # symlink (libX.1.dylib) ...
    real="$(readlink "$CACHE/$dep" || true)"; [[ -n "$real" ]] && cp -a "$CACHE/$real" "$L/"  # ... and its target
  done
done
[[ -f "$CACHE/LICENSE" ]] && cp "$CACHE/LICENSE" "$APP/Contents/Resources/llama/LICENSE-llama.cpp"
echo "$LLAMA_TAG" > "$APP/Contents/Resources/llama/VERSION.txt"
printf '%s\n' "$SECRET" > "$APP/Contents/Resources/cluster-secret.txt"
echo "$LLAMA_TAG" > "$APP/Contents/Resources/llama-tag.txt"

# icon
swift "$SRC/make-icon.swift" "$TMP/icon.png"
mkdir "$TMP/AppIcon.iconset"
for s in 16 32 128 256 512; do
  sips -z $s $s "$TMP/icon.png" --out "$TMP/AppIcon.iconset/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$TMP/icon.png" --out "$TMP/AppIcon.iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$TMP/AppIcon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"

# 4. ad-hoc sign: nested Mach-O files first, then the bundle
find "$APP/Contents/Resources/llama" -type f \( -name '*.dylib' -o -perm -u+x \) ! -name '*.txt' ! -name 'LICENSE*' \
  -exec codesign -s - -f {} \; 2>/dev/null
codesign -s - -f "$APP/Contents/MacOS/lanmesh-node"
codesign -s - -f "$APP"
codesign --verify --deep --strict "$APP" && echo "built $APP ($(du -sh "$APP" | cut -f1))"
