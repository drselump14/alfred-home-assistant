#!/usr/bin/env bash
# Build hass and install/update the Alfred workflow in the synced preferences folder.
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
prefs=$(defaults read com.runningwithcrayons.Alfred-Preferences syncfolder 2>/dev/null || echo "~/Library/Application Support/Alfred")
prefs="${prefs/#\~/$HOME}/Alfred.alfredpreferences"
dest="$prefs/workflows/user.workflow.8C1F3A52-4E2B-4A44-9C1B-6A1E5C0D0A00"
mkdir -p "$dest/assist.alfredui/bin"
plutil -convert xml1 -o "$dest/info.plist" workflow/info.json
cp workflow/icon.png "$dest/icon.png"
rm -rf "$dest/icons" && cp -R workflow/icons "$dest/icons"
cp workflow/extra-pane-config.json "$dest/extra-pane-config.json"
cp workflow/assist.alfredui/ui.json "$dest/assist.alfredui/ui.json"
mkdir -p "$dest/assist.alfredui/components"
cp workflow/assist.alfredui/components/*.json "$dest/assist.alfredui/components/"
cp target/release/hass "$dest/assist.alfredui/bin/hass"
echo "Installed to $dest (prefs.plist with your settings is left untouched)"

# Terminal CLI: `ha` -> this workflow's binary, plus zsh completion
mkdir -p "$HOME/.local/bin" "$HOME/.zfunc"
ln -sf "$dest/assist.alfredui/bin/hass" "$HOME/.local/bin/ha"
"$HOME/.local/bin/ha" completion zsh > "$HOME/.zfunc/_ha"
echo "Terminal: ~/.local/bin/ha (zsh completion in ~/.zfunc/_ha; open a new shell)"
