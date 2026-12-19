#!/bin/bash
# Double-click installer for macOS.
cd "$(dirname "$0")" || exit 1
xattr -dr com.apple.quarantine . 2>/dev/null
SECRET="$(tr -d '[:space:]' < cluster-secret.txt)"
TAG="$(tr -d '[:space:]' < llama-tag.txt 2>/dev/null)"
./install.sh --secret "$SECRET" --llama-tag "${TAG:-latest}" || { echo "Cai dat that bai"; read -r -p "Enter de dong"; exit 1; }
mkdir -p "$HOME/Applications"
rm -rf "$HOME/Applications/LanMesh Dashboard.app"
cp -R "LanMesh Dashboard.app" "$HOME/Applications/"
sleep 3
open "http://localhost:47811"
echo
echo "LanMesh da chay nen (tu khoi dong cung may). Dashboard: http://localhost:47811"
echo "App 'LanMesh Dashboard' da duoc them vao ~/Applications."
read -r -p "Nhan Enter de dong"
