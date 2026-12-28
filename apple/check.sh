#!/bin/sh
# Run in a GUI session on an Apple Silicon Mac. Never ask for account access.
set -eu
cd "$(dirname "$0")/.."
./apple/calendar.sh
calendar="blood/bin/Jarvis Calendar.app/Contents/MacOS/Calendar"
"$calendar" smoke | grep -Fx 'AppKit and EventKit ready.'

# A target with no source build phase can succeed with an empty bundle.
# Start from fresh derived data and check what Xcode would actually sign.
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
xcodebuild -quiet -project apple/JarvisHome.xcodeproj -scheme JarvisHome \
    -destination 'platform=macOS,variant=Mac Catalyst,arch=arm64' \
    CODE_SIGNING_ALLOWED=NO -derivedDataPath "$dir" build
contents="$dir/Build/Products/Debug-maccatalyst/Jarvis Home.app/Contents"
name=$(plutil -extract CFBundleExecutable raw "$contents/Info.plist")
home="$contents/MacOS/$name"
test -x "$home"
plutil -extract NSHomeKitUsageDescription raw "$contents/Info.plist" >/dev/null
xcrun vtool -show-build "$home" | grep -q MACCATALYST
nm -gU "$home" | grep -q ' T _jarvis_apple$'
otool -L "$calendar" | grep -q '/EventKit.framework/'
otool -L "$home" | grep -q '/HomeKit.framework/'
if otool -L "$calendar" "$home" | grep -Ei 'libswift|/SwiftUI.framework/'; then
    echo "Unexpected Swift dependency" >&2
    exit 1
fi
echo 'Blood Calendar and Home bundles verified.'
