#!/bin/sh
# Builds Wisp for Windows, on Windows (the workflow uses GitHub's Windows
# runner, in Git's bash).
#
#   windows/build-windows.sh OUT
#
# OUT gets Wisp-Windows.zip: a Wisp folder holding Wisp.exe (CEF's
# bootstrap, which starts wisp.dll inside Chromium's sandbox), Chromium
# (CEF) itself, and the built-in plugins. Nothing is installed: Wisp runs
# from the folder.

set -eu
out=${1:?usage: build-windows.sh OUT}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)

# Chromium (CEF) is fetched here, its checksum checked against CEF's index.
export CEF_PATH="${CEF_PATH:-$here/target/cef}"
(cd "$here" && cargo build --release --locked --lib)

cef=$(find "$CEF_PATH" -maxdepth 3 -type f -name libcef.dll -printf '%h\n' | head -n 1)
[ -n "$cef" ] || { echo "build-windows: CEF wasn't found in $CEF_PATH" >&2; exit 1; }
[ -f "$here/target/release/wisp.dll" ] || { echo "build-windows: wisp.dll wasn't built" >&2; exit 1; }

app=$(mktemp -d)/Wisp
mkdir -p "$app"
# Chromium's files (not its other programs), its languages, and Wisp.
for f in "$cef"/*; do
    case "$f" in *.exe) continue ;; esac
    [ -f "$f" ] && cp "$f" "$app/"
done
cp -R "$cef/locales" "$app/locales"
cp "$cef/bootstrap.exe" "$app/Wisp.exe"
cp "$here/Wisp.exe.manifest" "$app/Wisp.exe.manifest"
cp "$here/target/release/wisp.dll" "$app/wisp.dll"
cp -R "$here/../plugins" "$app/plugins"
find "$app/plugins" -name '__pycache__' -prune -exec rm -rf {} +

# The DLL is the one bootstrap.exe looks for, and exports what it calls.
grep -q RunWinMain "$app/wisp.dll" || { echo "build-windows: wisp.dll doesn't export RunWinMain" >&2; exit 1; }

rm -f "$out/Wisp-Windows.zip"
(cd "$(dirname "$app")" && 7z a -tzip -mx=9 "$out/Wisp-Windows.zip" Wisp >/dev/null)
(cd "$out" && sha256sum Wisp-Windows.zip >Wisp-Windows.zip.sha256)
echo "build-windows: Wisp for Windows in $out"
