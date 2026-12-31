#!/usr/bin/env bash
# The app as the user service starts it, with no screen: it must make its virtual desktop and open there, and the
# display must refuse a program without the cookie. Needs Xvfb, openbox and xwininfo. Argument: the program.
set -euo pipefail
program="$1"
work="$(mktemp -d)"
export HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" XDG_DATA_HOME="$work/home/.local/share"
mkdir -p "$HOME"
unset DISPLAY XAUTHORITY WAYLAND_DISPLAY

dbus-run-session -- "$program" --virtual-desktop > "$work/app.log" 2>&1 &
session=$!
trap 'kill $session 2>/dev/null || true; pkill -f -- "--virtual-desktop" || true; pkill Xvfb || true; pkill openbox || true; tail -50 "$work/app.log"' EXIT

found=""
for _ in $(seq 60); do
  sleep 2
  desktop="$(pgrep -n openbox || true)"
  [ -n "$desktop" ] || continue
  display="$(tr '\0' '\n' < "/proc/$desktop/environ" | sed -n 's/^DISPLAY=//p')"
  cookie="$(tr '\0' '\n' < "/proc/$desktop/environ" | sed -n 's/^XAUTHORITY=//p')"
  if DISPLAY="$display" XAUTHORITY="$cookie" xwininfo -root -tree 2>/dev/null | grep -qi 'codebot'; then
    found=yes
    break
  fi
done
[ -n "$found" ] || { echo "FAIL no window of CodeBot on a virtual desktop"; exit 1; }
echo "PASS CodeBot opened on its virtual desktop $display"
if DISPLAY="$display" XAUTHORITY=/dev/null xwininfo -root >/dev/null 2>&1; then
  echo "FAIL the display let in a program without the cookie"
  exit 1
fi
echo "PASS a program without the cookie is refused"
sleep 35
page="$(pgrep -n WebKitWebProces || true)"
[ -n "$page" ] || { echo "FAIL no web page process"; exit 1; }
used_ticks() { sed 's/.*) //' "/proc/$page/stat" | awk '{ print $12 + $13 }'; }
before="$(used_ticks)"
sleep 10
after="$(used_ticks)"
percent=$(((after - before) * 10 / $(getconf CLK_TCK) ))
if [ "$percent" -gt 100 ]; then
  echo "FAIL the page of an unused window uses $percent % of a processor core"
  exit 1
fi
echo "PASS the page of an unused window uses $percent % of a processor core"
[ "$(stat -c %a "$cookie")" = 600 ] && echo "PASS the cookie file is for the user only"
