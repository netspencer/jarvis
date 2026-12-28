#!/bin/sh
# Build the example as a downstream consumer with just the protocol sources.
set -eu
cd "$(dirname "$0")"
export PATH="$PWD/../.local/toolchain/bin:/opt/homebrew/opt/llvm/bin:$PATH"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -R examples pkg "$tmp/"
cd "$tmp"
cat > workspace.blood <<'EOF'
Workspace {
    members: ["pkg/smarthome","pkg/houseprotocol","pkg/ecovacs","pkg/homeassistant","examples/house","examples/appledemo","pkg/objc","pkg/foundation","pkg/eventkit","pkg/homekit","pkg/appleui","pkg/keychain"]
    toolchain: "0.0.25"
}
EOF
export BLOOD_CC=/usr/bin/clang
blood test
blood build appledemo.main -o appledemo
./appledemo
blood build house.main -o house
./house
