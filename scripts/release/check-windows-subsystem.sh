#!/usr/bin/env bash
# Fails when a Windows program is a console program (PE subsystem 3): Windows then opens a terminal window with the app.
# A window program has subsystem 2 (`windows_subsystem` in crates/tauri-shell/src/main.rs).
# Use: check-windows-subsystem.sh <program.exe>
set -euo pipefail
exe="${1:?the program}"
number() { od -An -v "-tu$2" "-j$1" "-N$2" "$exe" | tr -d '[:space:]'; }
pe="$(number 60 4)"
# "PE\0\0" read as a little-endian number; the subsystem is 92 bytes after it, in 32-bit and 64-bit programs.
[ "$(number "$pe" 4)" = 17744 ] || { echo "::error::$exe is not a Windows program."; exit 1; }
subsystem="$(number $((pe + 92)) 2)"
if [ "$subsystem" != 2 ]; then
  echo "::error::$exe has PE subsystem $subsystem, not 2 (window program): it opens a terminal window on Windows."
  exit 1
fi
echo "$exe is a window program (PE subsystem 2)."
