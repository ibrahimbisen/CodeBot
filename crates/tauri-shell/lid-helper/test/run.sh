#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
service="app.codebot.test.lid"
identity="${APPLE_SIGNING_IDENTITY:?Set APPLE_SIGNING_IDENTITY to the Developer ID identity.}"
work="$(mktemp -d)"
world="$work/world"
mkdir "$world"
domain="gui/$(id -u)"
finish() { launchctl bootout "$domain/$service" 2>/dev/null || true; rm -rf "$work"; }
trap finish EXIT

build() { xcrun clang -std=c17 -Wall -Wextra -Werror -fblocks "$@"; }
build -o "$work/state" "$here/state.c"
"$work/state"
build -DLID_TEST -o "$work/helper" "$here/../main.c"
build -o "$work/client" "$here/client.c"
cp "$work/client" "$work/stranger"
cp "$work/client" "$work/impostor"
sign() { codesign --force --options runtime --timestamp=none "$@" 2>/dev/null; }
sign --identifier app.codebot.test.client --sign "$identity" "$work/client"
sign --identifier app.codebot.test.client --sign - "$work/impostor"
sign --identifier app.codebot.test.other --sign "$identity" "$work/stranger"

cat > "$work/$service.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$service</string>
<key>ProgramArguments</key><array><string>$work/helper</string></array>
<key>EnvironmentVariables</key><dict><key>LID_TEST_DIR</key><string>$world</string></dict>
<key>MachServices</key><dict><key>$service</key><true/></dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>1</integer>
</dict></plist>
PLIST

failed=0
expect() {
  if [ "$2" = "$3" ]; then echo "OK    $1"; else echo "FAIL  $1: got '$2', want '$3'"; failed=1; fi
}
log() { tr '\n' ' ' < "$world/log"; }
clear_log() { : > "$world/log"; }
wait_for() { for _ in $(seq 120); do [ "$(log)" = "$1" ] && return; sleep 0.1; done; }
blocked() { [ -e "$world/blocked" ] && echo yes || echo no; }

clear_log
touch "$world/blocked" "$world/charger" "$world/closed" "$world/causes"
launchctl bootstrap "$domain" "$work/$service.plist"
wait_for "allow sleep "
expect "a start after a crash or a boot puts sleep back" "$(log)" "allow sleep "
clear_log
expect "a program with another name is refused" "$("$work/stranger" 2 || true)" "refused"
expect "the right name without our certificate is refused" "$("$work/impostor" 2 || true)" "refused"
expect "nothing changed for them" "$(log)$(blocked)" "no"
expect "an unknown request gets no effect" "$("$work/client" 9 || true)$(log)" "refused"
expect "the app prevents sleep" "$("$work/client" 2) $(log)" "done prevent "
clear_log
rm "$world/charger"; notifyutil -p app.codebot.test.power
wait_for "allow sleep "
expect "unplugged with the lid closed" "$(log)" "allow sleep "
touch "$world/charger"; clear_log
"$work/client" 2 > /dev/null; clear_log
touch "$world/hot"; notifyutil -p app.codebot.test.heat
wait_for "allow sleep "
expect "too hot" "$(log)" "allow sleep "
rm "$world/hot"; "$work/client" 2 > /dev/null
expect "stays off until the lid opens" "$(blocked)" "no"
rm "$world/closed"; clear_log; "$work/client" 2 > /dev/null; sleep 3
expect "works again after the lid opened" "$(blocked)" "yes"
touch "$world/closed"; clear_log
wait_for "allow sleep "
expect "the app is silent" "$(log)" "allow sleep "
"$work/client" 2 > /dev/null; clear_log
launchctl kill SIGKILL "$domain/$service"
wait_for "allow sleep "
expect "the helper was killed" "$(log)" "allow sleep "
"$work/client" 2 > /dev/null; clear_log
expect "the switch goes off" "$("$work/client" 1) $(blocked)" "done no"
"$work/client" 2 > /dev/null; clear_log
launchctl kill SIGTERM "$domain/$service"
wait_for "allow "
expect "the computer shuts down" "$(log)" "allow "
clear_log
expect "the helper is removed" "$("$work/client" 3)" "done"
sleep 0.5
expect "it removes its files and its job" "$(log)" "remove-files remove-job "
exit "$failed"
