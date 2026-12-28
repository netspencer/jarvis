#!/bin/sh
# Optional EventKit permission host. No calendar access during build or launch.
set -eu
cd "$(dirname "$0")"
app="../blood/bin/Jarvis Calendar.app"
mkdir -p "$app/Contents/MacOS"
xcrun --sdk macosx swiftc -target "$(uname -m)-apple-macosx14.0" -parse-as-library \
  -O Publisher.swift Companion.swift Calendar.swift -o "$app/Contents/MacOS/Calendar.next"
mv "$app/Contents/MacOS/Calendar.next" "$app/Contents/MacOS/Calendar"
file="$app/Contents/Info.plist"
plutil -create xml1 "$file"
plutil -insert CFBundleIdentifier -string local.jarvis.blood.calendar "$file"
plutil -insert CFBundleName -string 'Jarvis Calendar' "$file"
plutil -insert CFBundleExecutable -string Calendar "$file"
plutil -insert CFBundlePackageType -string APPL "$file"
plutil -insert CFBundleVersion -string 1 "$file"
plutil -insert CFBundleShortVersionString -string 0.1.0 "$file"
plutil -insert LSMinimumSystemVersion -string 14.0 "$file"
plutil -insert NSCalendarsFullAccessUsageDescription -string 'Choose calendars to share today and tomorrow with your private Jarvis controller. Jarvis reads events and never edits them.' "$file"
codesign --force --sign "${JARVIS_SIGN_IDENTITY:--}" "$app"
codesign --verify --strict "$app"
