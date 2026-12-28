#!/bin/sh
set -eu
cd "$(dirname "$0")"
export PATH="$PWD/../.local/toolchain/bin:$PATH"
if [ "$(uname -s)" = Darwin ] && command -v brew >/dev/null; then
  export BLOOD_CC="${BLOOD_CC:-/usr/bin/clang}"
  export BLOOD_WASM_LD="${BLOOD_WASM_LD:-$(brew --prefix lld)/bin/wasm-ld}"
  export PATH="$(dirname "$BLOOD_CC"):$(dirname "$BLOOD_WASM_LD"):$PATH"
fi
blood --version | grep -F 'blood 0.0.25 ' || { echo 'Install Blood 0.0.25 first.' >&2; exit 1; }
# First populate Blood's local provenance receipts from package.lock.
blood pkg fetch
blood --frozen check --all-errors
blood --frozen test
mkdir -p bin ../.local/native
BLOOD_CC="${BLOOD_WASM_CC:-$(brew --prefix llvm)/bin/clang}" blood --frozen build browser.open --target wasm32-unknown-unknown --emit cdylib --opt z -o public/app.wasm

[ -x ../web/node_modules/.bin/esbuild ] || npm ci --prefix ../web
bundle() {
  ../web/node_modules/.bin/esbuild "$1" --bundle --format=esm --minify --outfile="$2"
}
bundle host.js public/host.js
bundle display.js public/jarvis-tv.js
cp display.html public/display.html
./pack.sh
node --test agent.test.mjs
./mac-app.sh
if [ "${1:-}" = --with-baseline ]; then
  npm --prefix ../web run build
  assets=../web/dist/assets
  cp public/jarvis-tv.js "$assets/jarvis-tv.js"
  cp display.html "$assets/jarvis-tv.html"
  cp public/app.wasm "$assets/jarvis-tv.wasm"
fi
