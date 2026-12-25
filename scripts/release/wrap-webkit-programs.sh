#!/usr/bin/env bash
set -euo pipefail
start="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/build/linux/webkit-program.sh"
cd /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1
for name in WebKitNetworkProcess WebKitWebProcess; do
  [ -f "$name.program" ] || sudo mv "$name" "$name.program"
  sudo install -m 755 "$start" "$name"
done
