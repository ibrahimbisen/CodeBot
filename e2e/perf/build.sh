#!/bin/bash
# Builds what the RAM measurement needs. Run it through ~/Developer/heavy-lock.sh (one lock wait).
# 1. Electron production bundle (electron-vite build, no packaging) into out-perf-app/.
# 2. Tauri shell web bundle into .codebot-build/perf/tauri-web-dist (the tracked web/dist stays untouched).
# 3. One release cargo build: the Tauri shell (custom-protocol, as `cargo tauri build` does, and test-mode, because a
#    release has no test mode) and the sidecars of app B.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
PERF=$REPO/.codebot-build/perf
NODE_DIR=${CODEBOT_E2E_NODE_DIR:-$HOME/Developer/tools/node-v24.24.0-darwin-arm64/bin}
export PATH="$NODE_DIR:$PATH"
cd "$REPO"
mkdir -p "$PERF/bin" "$PERF/logs"
step() { echo "== $(date +%H:%M:%S) $*"; }
if [ "${SKIP_JS:-0}" != 1 ]; then
  step "electron-vite build (production) -> out-perf-app"
  start=$(date +%s)
  node node_modules/electron-vite/bin/electron-vite.js build --outDir out-perf-app
  node -e '
    const fs = require("fs"); const p = JSON.parse(fs.readFileSync("package.json","utf8"));
    fs.writeFileSync("out-perf-app/package.json", JSON.stringify({name:p.name, productName:p.productName, version:p.version, main:"main/start.js", type:"module", private:true}, null, 2) + "\n");'
  echo "electron-vite build: $(( $(date +%s) - start )) s"
  step "tauri web (vite build) -> $PERF/tauri-web-dist"
  start=$(date +%s)
  node node_modules/vite/bin/vite.js build --config crates/tauri-shell/web/vite.config.ts --outDir "$PERF/tauri-web-dist" --emptyOutDir --logLevel warn
  echo "tauri web build: $(( $(date +%s) - start )) s"
fi
step "cargo build --release (tauri shell)"
start=$(date +%s)
TAURI_CONFIG="{\"build\":{\"frontendDist\":\"$PERF/tauri-web-dist\"}}" \
  cargo build --release --offline -p codebot-tauri-shell --features tauri/custom-protocol,test-mode
step "cargo build --release (sidecars of app B)"
cargo build --release --offline -p codebot-core --bin codebot-core -p codebot-db --bin codebot-db-host --bin codebot-main-db \
  -p codebot-providers --bin provider-host -p codebot-browser --bin codebot-browser-host
echo "cargo release builds: $(( $(date +%s) - start )) s"
for b in codebot-tauri-shell codebot-core codebot-db-host codebot-main-db provider-host codebot-browser-host; do
  cp "$CARGO_TARGET_DIR/release/$b" "$PERF/bin/$b"
done
ls -la "$PERF/bin"
step done
