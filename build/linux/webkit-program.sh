#!/bin/sh
program="$(readlink -f "$0")"
libraries="${program%/x86_64-linux-gnu/webkit2gtk-4.1/*}"
export LD_LIBRARY_PATH="$libraries${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$program.program" "$@"
