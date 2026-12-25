#!/usr/bin/env bash
# Fails when the program of a release has a part of the test mode (crates/os/src/test_mode.rs): with it, another program
# on the computer could choose the keys, the dialogs and the scripts of the app. The names below are the switches and
# the commands of the tests; the Rust test `the_check_of_a_release_knows_every_switch_of_the_tests` keeps the list full.
# Use: check-no-test-mode.sh <program>
#      check-no-test-mode.sh --test-build <program>   the opposite: fails when a name is not in a test build
set -euo pipefail
names='CODEBOT_SHELL_TEST_|SPIKE_EVAL_FILE|SPIKE_REPORT_DIR|SPIKE_TRACE|SPIKE_EXIT_AFTER_REPORT|CODEBOT_OVERLAYS_SHOW_IN_TEST|CODEBOT_OVERLAYS_RECLAIM_MS|CODEBOT_TEST_NOTIFICATIONS_FILE|CODEBOT_TEST_IDLE_SECONDS_FILE|CODEBOT_SAFE_STORAGE_TEST_PASSWORD|CODEBOT_MESSAGING_TEST_ORIGIN|CODEBOT_BROWSER_TESTS|shell_test_|overlays-test-eval|test mode: '
expected=no
if [ "${1:-}" = --test-build ]; then expected=yes; shift; fi
program="${1:?the program}"
[ -s "$program" ] || { echo "::error::There is no program $program."; exit 1; }
wrong=()
IFS='|' read -r -a list <<<"$names"
for name in "${list[@]}"; do
  found=no
  if LC_ALL=C grep -aqF -- "$name" "$program"; then found=yes; fi
  [ "$found" = "$expected" ] || wrong+=("$name")
done
if [ "${#wrong[@]}" -gt 0 ]; then
  if [ "$expected" = no ]; then
    echo "::error::$program has parts of the test mode: ${wrong[*]}. Build it with the release profile and without the feature test-mode."
  else
    echo "::error::$program is no test build: it does not have ${wrong[*]}."
  fi
  exit 1
fi
if [ "$expected" = no ]; then echo "$program has no part of the test mode."; else echo "$program has every part of the test mode."; fi
