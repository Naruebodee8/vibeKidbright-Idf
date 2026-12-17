#!/bin/bash
# Usage: bash scripts/verify-macos-dmg.sh file.dmg [true if Developer ID distribution]
set -euo pipefail
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || { echo 'Run on an Apple Silicon Mac'; exit 2; }
[[ -f "${1:-}" ]] || { echo 'Supply one DMG'; exit 2; }
sw_vers
uname -m
work=$(mktemp -d "${TMPDIR:-/tmp}/vibekidbright.XXXXXX")
mount="$work/volume"
mkdir "$mount"
hdiutil verify "$1"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$1"
trap 'hdiutil detach "$mount"' EXIT
apps=("$mount"/*.app)
[[ ${#apps[@]} == 1 && -d "${apps[0]}" ]]
app="$work/${apps[0]##*/}"
ditto "${apps[0]}" "$app"
hdiutil detach "$mount"
trap - EXIT
executable=$(/usr/libexec/PlistBuddy -c 'Print CFBundleExecutable' "$app/Contents/Info.plist")
binary="$app/Contents/MacOS/$executable"
lipo -verify_arch arm64 "$binary"
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Signature=|TeamIdentifier=|Authority='
if [[ "${2:-false}" == true ]]; then
  codesign -dv --verbose=4 "$app" 2>&1 | grep 'Authority=Developer ID Application:'
  xcrun stapler validate "$1"
  spctl --assess --type execute -vv "$app"
else
  echo 'Test artifact. Public Gatekeeper acceptance has not been established.'
fi
# Open a separate copy via Launch Services. Match its full executable path
# so an already-running IDE cannot satisfy the liveness check.
open -n "$app"
sleep 15
pid=$(ps -axww -o pid=,command= | awk -v binary="$binary" '{pid=$1; sub(/^[ ]*[0-9]+[ ]+/, ""); if ($0==binary || index($0,binary " ")==1) found=pid} END{print found}')
[[ -n "$pid" ]] || { echo "App exited during startup: $app"; exit 1; }
echo "Copied app process alive after 15s (pid $pid). UI, Unity and USB require manual checks."
echo "Test copy: $app"
