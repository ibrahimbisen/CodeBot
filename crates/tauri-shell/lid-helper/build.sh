#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
label="app.codebot.desktop.lid"
out="${1:-$here/../../../.codebot-build/tauri-resources/lid-helper}"
identity="${APPLE_SIGNING_IDENTITY:--}"
mkdir -p "$out"
xcrun clang -std=c17 -Os -Wall -Wextra -Werror -fblocks -fstack-protector-strong -arch arm64 -mmacosx-version-min=13.0 \
  -framework CoreFoundation -framework IOKit \
  -Wl,-sectcreate,__TEXT,__info_plist,"$here/Info.plist" \
  -Wl,-sectcreate,__TEXT,__launchd_plist,"$here/launchd.plist" \
  -o "$out/$label" "$here/main.c"
timestamp=(--timestamp)
if [ "$identity" = - ]; then timestamp=(--timestamp=none); fi
codesign --force --options runtime "${timestamp[@]}" --identifier "$label" --sign "$identity" "$out/$label"
codesign --verify --strict "$out/$label"
echo "Built $out/$label"
