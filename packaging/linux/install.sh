#!/bin/sh
# Installs Streambox for the current user (no root needed).
set -e
cd "$(dirname "$0")"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/256x256/apps"
install -m 755 streambox "$HOME/.local/bin/streambox"
install -m 644 streambox.png "$HOME/.local/share/icons/hicolor/256x256/apps/streambox.png"
sed "s|^Exec=.*|Exec=$HOME/.local/bin/streambox|" streambox.desktop > "$HOME/.local/share/applications/streambox.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$HOME/.local/share/applications" || true
echo "Installed. Find \"Streambox\" in your app menu."
