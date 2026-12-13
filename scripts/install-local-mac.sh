#!/bin/sh
set -eu
source_app="${1:-dist/mac-arm64/OpenBot Code.app}"
identity="${CODEBOT_MAC_SIGN_IDENTITY:-E8F7BB41EE6B60F8B9812E30831D9770344D7EFD}"
target="$HOME/Applications/OpenBot Code.app"
mkdir -p "$HOME/Applications"
rm -rf "$target"
ditto "$source_app" "$target"
xattr -cr "$target"
feed_url="${CODEBOT_UPDATE_URL:-https://github.com/ibrahimbisen/CodeBot/releases/latest/download/}"
printf "provider: generic\nurl: %s\nupdaterCacheDirName: codebot-updater\n" "$feed_url" > "$target/Contents/Resources/app-update.yml"
codesign --force --deep --timestamp --options runtime \
  --entitlements build/entitlements.mac.inherit.plist --sign "$identity" "$target"
codesign --force --timestamp --options runtime \
  --entitlements build/entitlements.mac.plist --sign "$identity" "$target"
codesign --verify --deep --strict "$target"
codesign -dv "$target" 2>&1 | grep -E "^Authority=Developer|^TeamIdentifier"
