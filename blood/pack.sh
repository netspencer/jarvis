#!/bin/sh
# Run from build.sh after building the browser. Never walk a household data directory.
set -eu
cd "$(dirname "$0")"
root=$(pwd -P)
dest="$root/bin"
html="public/index.html public/style.css public/app.wasm public/host.js public/display.html public/jarvis-tv.js"
if [ "${1:-}" = --native-only ]; then
  dest="$root/bin/native"
  html=""
fi
mkdir -p "$dest"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R workspace.blood package.lock server browser core examples pkg apple "$stage/"
# Link the three non-system libraries into the local build.
mkdir "$stage/server/lib"
for lib in lzma zstd crypto; do
  cp -L "/opt/homebrew/lib/lib$lib.a" "$stage/server/lib/"
done
sed -i '' "s|-L/opt/homebrew/lib|-Llib|" "$stage/server/package.blood"
{
  echo 'namespace server'
  echo 'priv fn resource(path:str) -> Vec<u8> needs {std.sys.Fs} {'
  echo '    let encoded=match path {'
  for file in $html server/schema.sql ../migrations/001_core.sql ../migrations/002_reminders.sql; do
    test -s "$file" && test ! -L "$file" || exit 1
    printf '        "%s" => "' "$file"
    base64 -i "$file" -o "$stage/resource.b64"
    tr -d '\n' < "$stage/resource.b64"
    printf '"\n'
  done
  echo '        _ => return []'
  echo '    }'
  echo '    std.enc.base64_decode_vec(encoded,.Standard) ?? []'
  echo '}'
} > "$stage/server/assets.blood"
cd "$stage"
stage=$(pwd -P)
export MACOSX_DEPLOYMENT_TARGET="$(sw_vers -productVersion | cut -d. -f1,2)"
blood --frozen build server.main -o jarvis
if otool -L jarvis | tail -n +2 | grep -Ev '^[[:space:]]*/(usr/lib|System/Library)/'; then
  echo "Jarvis still needs a third-party dynamic library" >&2
  exit 1
fi
mkdir smoke
(cd smoke && JARVIS_DB="$stage/smoke/test.sqlite" ../jarvis devices | grep -Fx '[]')
mv jarvis "$dest/jarvis.next"
mv "$dest/jarvis.next" "$dest/jarvis"
