#!/bin/sh
# Optional Finder bundle around the same executable as the home server.
set -eu
cd "$(dirname "$0")"
dest="$PWD/bin"
if [ "${1:-}" = --native-only ]; then dest="$dest/native"; fi
app="$dest/Jarvis.app"
mkdir -p "$app/Contents/MacOS"
cp "$dest/jarvis" "$app/Contents/MacOS/Jarvis.next"
mv "$app/Contents/MacOS/Jarvis.next" "$app/Contents/MacOS/Jarvis"
file="$app/Contents/Info.plist"
plutil -create xml1 "$file"
plutil -insert CFBundleIdentifier -string local.jarvis.blood.desktop "$file"
plutil -insert CFBundleName -string Jarvis "$file"
plutil -insert CFBundleExecutable -string Jarvis "$file"
plutil -insert CFBundlePackageType -string APPL "$file"
plutil -insert CFBundleVersion -string 1 "$file"
plutil -insert CFBundleShortVersionString -string 0.1.0 "$file"
plutil -insert NSHighResolutionCapable -bool YES "$file"
plutil -insert LSEnvironment -json '{"JARVIS_DESKTOP":"1"}' "$file"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
