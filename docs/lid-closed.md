# Keep working with the lid closed

A closed lid puts a Mac to sleep, also while an app holds a power assertion. Only the system setting
`pmset disablesleep` stops that, and it needs root. macOS 27 no longer names it in the man page, but `pmset` and the
kernel (`SleepDisabled` of `IOPMrootDomain`) still have it.

## Parts

| Part | Job |
| --- | --- |
| `crates/tauri-shell/lid-helper/` | The helper that runs as root (C, about 250 lines) |
| `crates/tauri-shell/src/features/lid.rs` | Decides when the app asks for it; turns the display off |
| `crates/tauri-shell/src/features/lid_helper.rs` | Installs the helper and talks to it |
| `crates/tauri-shell/tauri.lid-helper.mac.conf.json` | Puts the helper in `Contents/Library/LaunchServices` |

## Why SMJobBless

Apple says that an app with an `SMAppService` daemon must be notarized (`SMAppService.h`). The app is signed with
Developer ID and not notarized. `SMJobBless` is deprecated since macOS 13, but the header asks only for signatures, and
macOS 27 still has it. macOS checks both signatures, asks for the password of an administrator, and copies the helper to
`/Library/PrivilegedHelperTools`, which only root can change. Use `SMAppService` when the app is notarized.
The app finds `SMJobBless` at run time, so it still starts on a macOS version without it.

## Rules

- The app asks every 20 seconds while the switch is on, the Mac charges and there is a reason: "Keep this computer
  awake" is on, the computer serves, or agents work (and 2 minutes after).
- A request is good for 90 seconds. The helper puts normal sleep back when no new request comes (quit, crash, removed
  app), without the charger, at serious heat, when it starts (boot, its own crash) and when it stops.
- The app tells the helper at a normal quit. At an update it does not, so the Mac stays awake for the restart.
- After the helper puts sleep back, a closed lid that must cause sleep makes it call `pmset sleepnow`. The kernel does
  not look at the lid again by itself.
- After serious heat it stays off until the lid opens.
- The switch that goes off removes the helper, its files and its launchd job. The next time, macOS asks again.
- An app update does not ask. The installed helper stays until the switch goes off and on. Keep the three requests of
  `main.c` working when the helper changes.
- While it is active, "Sleep" in the Apple menu does not work, because macOS stops all sleep.
- The helper also resets a `disablesleep` that the user set by hand.

## Security

- The helper takes 3 numbers: allow sleep, prevent sleep, remove itself. No text, path or command comes from the app.
- It starts only `/usr/bin/pmset` and `/bin/launchctl` with fixed arguments and an empty environment.
- `xpc_connection_set_peer_code_signing_requirement` refuses each message that is not from `app.codebot.desktop` signed
  with Developer ID by team `PBF542K4U3`. macOS checks the audit token, so a reused process number does not help.
- The app has the hardened runtime and no entitlement for library injection or debugging.
- A local program can still start the real app with its own settings. The most it gets is a Mac that stays awake on the
  charger.
- The lock does not change. The app turns the display off under the closed lid, which starts the lock rules of the user.

## Check it

`APPLE_SIGNING_IDENTITY=<identity> crates/tauri-shell/lid-helper/test/run.sh` runs the state checks and the real helper
as a normal user with a fake power system. It does not change the power settings.

Put everything back by hand:

```
sudo sh -c 'launchctl bootout system/app.codebot.desktop.lid; rm -f /Library/LaunchDaemons/app.codebot.desktop.lid.plist /Library/PrivilegedHelperTools/app.codebot.desktop.lid; pmset -a disablesleep 0'
```
