#!/bin/bash
PL="$HOME/Library/LaunchAgents/com.lanmesh.node.plist"
launchctl unload "$PL" 2>/dev/null; rm -f "$PL"
pkill -f "$HOME/.lanmesh/" 2>/dev/null
rm -rf "$HOME/Applications/LanMesh Dashboard.app"
echo "Da go LanMesh. Thu muc ~/.lanmesh duoc giu lai (xoa tay neu muon)."
read -r -p "Enter de dong"
