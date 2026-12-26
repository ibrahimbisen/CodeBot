#!/bin/bash
# Builds "CodeBot Lock Probe.app" (Apple silicon and Intel) into the folder given as the first argument, default
# ~/CodeBot-lock-probe-app. CODEBOT_SIGNING_IDENTITY signs it with a certificate; without it the signature is ad hoc,
# which is enough for one test on the Mac that builds it.
set -euo pipefail
source_dir="$(cd "$(dirname "$0")" && pwd)"
out="${1:-$HOME/CodeBot-lock-probe-app}"
app="$out/CodeBot Lock Probe.app"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

for arch in arm64 x86_64; do
  nice -n 15 swiftc -O -swift-version 5 -target "$arch-apple-macos14.0" -o "$work/$arch" "$source_dir/probe.swift"
done
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
lipo -create "$work/arm64" "$work/x86_64" -output "$app/Contents/MacOS/lock-probe"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>com.codebot.lockprobe</string>
  <key>CFBundleName</key><string>CodeBot Lock Probe</string>
  <key>CFBundleExecutable</key><string>lock-probe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
</dict>
</plist>
PLIST
codesign --force --options runtime --sign "${CODEBOT_SIGNING_IDENTITY:--}" "$app"
codesign --verify --strict "$app"
echo "$app"
