#!/bin/sh
program="$(readlink -f "$0")"
libraries="${program%/x86_64-linux-gnu/webkit2gtk-4.1/*}"
export LD_LIBRARY_PATH="$libraries${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export GST_REGISTRY_1_0="${XDG_CACHE_HOME:-$HOME/.cache}/app.codebot.desktop/gstreamer-1.0.bin"
exec "$program.program" "$@"
