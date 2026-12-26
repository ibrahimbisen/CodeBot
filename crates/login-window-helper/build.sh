#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$here/../.."
label="app.codebot.desktop.loginwindow"
program="codebot-login-window"
out="${1:-$root/.codebot-build/tauri-resources/login-window}"
identity="${APPLE_SIGNING_IDENTITY:--}"
version="${CODEBOT_APP_VERSION:?Set CODEBOT_APP_VERSION.}"
target="${CARGO_TARGET_DIR:-$root/target}"

(cd "$root" && cargo build --release --locked --target aarch64-apple-darwin -p codebot-login-window-helper)

bundle="$out/CodeBotLoginWindow.app"
rm -rf "$bundle"
mkdir -p "$bundle/Contents/MacOS"
cp "$target/aarch64-apple-darwin/release/$program" "$bundle/Contents/MacOS/$program"
cat > "$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$label</string>
  <key>CFBundleExecutable</key><string>$program</string>
  <key>CFBundleName</key><string>CodeBot Login Window</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$bundle/Contents/Info.plist" >/dev/null
timestamp=(--timestamp)
if [ "$identity" = - ]; then timestamp=(--timestamp=none); fi
codesign --force --options runtime "${timestamp[@]}" --sign "$identity" "$bundle"
codesign --verify --strict --deep "$bundle"
echo "Built $bundle"
