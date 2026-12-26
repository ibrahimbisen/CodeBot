#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
built="${CARGO_TARGET_DIR:-target}/lock-screen-service"
RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-pc-windows-msvc --target-dir "$built" -p codebot-lock-screen --bin codebot-lock-screen-service
RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-pc-windows-msvc --target-dir "$built" -p codebot-before-sign-in
program="$built/x86_64-pc-windows-msvc/release/codebot-lock-screen-service.exe"
if grep -aqi "vcruntime140" "$program"; then
  echo "::error::The service needs vcruntime140.dll, which a new PC does not have."
  exit 1
fi
folder=.codebot-build/tauri-resources/lock-screen
mkdir -p "$folder"
cp "$program" "$folder/"
before="$built/x86_64-pc-windows-msvc/release/codebot-before-sign-in.exe"
if grep -aqi "vcruntime140" "$before"; then
  echo "::error::The program for access before sign-in needs vcruntime140.dll, which a new PC does not have."
  exit 1
fi
cp "$before" "$folder/"
: > "$folder/app-release.json"
: > "$folder/app-release.json.sig"
bash scripts/release/check-windows-subsystem.sh "$folder/codebot-lock-screen-service.exe"
bash scripts/release/check-windows-subsystem.sh "$folder/codebot-before-sign-in.exe"
