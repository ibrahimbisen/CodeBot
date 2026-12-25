#!/usr/bin/env bash
set -euo pipefail
media="${1:?Usage: prepare-appimage.sh <new folder for the media plugins>}"
start="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/build/linux/webkit-program.sh"
libraries=/usr/lib/x86_64-linux-gnu
plugins=(
  alaw apetag app audioconvert audiofx audioparsers audioresample autodetect coreelements deinterlace flac id3demux
  interleave isomp4 matroska mpg123 mulaw ogg opus playback pulseaudio typefindfunctions videoconvert videofilter
  videoscale volume vorbis vpx wavparse
)

for name in WebKitNetworkProcess WebKitWebProcess; do
  program="$libraries/webkit2gtk-4.1/$name"
  [ -f "$program.program" ] || sudo mv "$program" "$program.program"
  sudo install -m 755 "$start" "$program"
done

mkdir "$media"
for name in "${plugins[@]}"; do cp "$libraries/gstreamer-1.0/libgst$name.so" "$media/"; done
