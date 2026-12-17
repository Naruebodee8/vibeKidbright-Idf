#!/bin/bash
# Usage: bash scripts/verify-macos-dmg.sh file.dmg [true if Developer ID distribution]
set -euo pipefail
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || { echo 'Run on an Apple Silicon Mac'; exit 2; }
[[ -f "${1:-}" ]] || { echo 'Supply one DMG'; exit 2; }
sw_vers
uname -m
tmp="${TMPDIR:-/tmp}"
work=$(mktemp -d "${tmp%/}/vibekidbright.XXXXXX")
work=$(cd "$work" && pwd -P)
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
lipo "$binary" -verify_arch arm64
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Signature=|TeamIdentifier=|Authority='
if [[ "${2:-false}" == true ]]; then
  codesign -dv --verbose=4 "$app" 2>&1 | grep 'Authority=Developer ID Application:'
  xcrun stapler validate "$1"
  spctl --assess --type execute -vv "$app"
else
  echo 'Test artifact. Public Gatekeeper acceptance has not been established.'
fi
# Launch Services may resolve /var to /private/var. Compare file identity
# instead of matching the display string from ps (which can include flags).
open -n "$app"
sleep 15
pid=$(python3 - "$binary" <<'PY'
import ctypes, os, sys
lib = ctypes.CDLL("/usr/lib/libproc.dylib")
buf = ctypes.create_string_buffer(4096)
for candidate in os.popen("ps -ax -o pid="):
    process = int(candidate)
    if lib.proc_pidpath(process, buf, len(buf)) <= 0:
        continue
    path = os.fsdecode(buf.value)
    if os.path.basename(path) != os.path.basename(sys.argv[1]):
        continue
    print(f"Found PID {process}: {path}", file=sys.stderr)
    try:
        if os.path.samefile(path, sys.argv[1]):
            print(process)
            break
    except OSError as exc:
        print(exc, file=sys.stderr)
PY
)
if [[ -z "$pid" ]]; then
  echo "No live process for the copied executable: $binary"
  ls -lt "$HOME/Library/Logs/DiagnosticReports/" | grep -i kidbright || true
  exit 1
fi
echo "Copied app process alive after 15s (pid $pid). UI, Unity and USB require manual checks."
echo "Test copy: $app"
