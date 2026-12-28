#!/bin/sh
# Xcode supplies a derived-file destination. Blood owns the app entry point.
set -eu
cd "$(dirname "$0")/../blood"
export PATH="$PWD/../.local/toolchain/bin:$PATH"
export BLOOD_CC=/usr/bin/clang
unset SDKROOT MACOSX_DEPLOYMENT_TARGET IPHONEOS_DEPLOYMENT_TARGET
archive="$DERIVED_FILE_DIR/libJarvisHome.a"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R workspace.blood package.lock server browser core examples pkg apple "$stage/"
cp ../apple/entry.blood "$stage/apple/"
cd "$stage"
blood --frozen build apple.entry --target maccatalyst-arm64 --emit staticlib -o "$archive"
sdk=$(xcrun --sdk macosx --show-sdk-path)
mkdir -p "$(dirname "$1")"
# No C or ObjC bootstrap. Set the archive's Blood export as the Mach-O entry.
xcrun --sdk macosx clang -target arm64-apple-ios17.4-macabi -isysroot "$sdk" \
  -F"$sdk/System/iOSSupport/System/Library/Frameworks" -L"$sdk/System/iOSSupport/usr/lib" \
  -Wl,-e,_jarvis_apple "$archive" -framework UIKit -framework Foundation \
  -framework EventKit -Wl,-needed_framework,HomeKit -lobjc -o "$1"
test -x "$1"
