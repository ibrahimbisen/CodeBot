#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
cargo build --release -p codebot-lock-screen --bin codebot-lock-screen-service
target="${CARGO_TARGET_DIR:-target}"
folder=.codebot-build/tauri-resources/lock-screen
mkdir -p "$folder"
cp "$target/release/codebot-lock-screen-service.exe" "$folder/"
bash scripts/release/check-windows-subsystem.sh "$folder/codebot-lock-screen-service.exe"
