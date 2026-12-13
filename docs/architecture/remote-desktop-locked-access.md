# Remote desktop on a locked computer

Server Settings > Remote desktop has the switch "Allow access when this computer is locked". It is off
by default and shows only for this computer's server (the local app is the owner). Turning it on or off
installs or removes a system helper, so the operating system asks for administrator approval at the
computer. The access policy (owner, admins or members, and "Ask on this computer") stays as it is.
With "Ask on this computer" on, nobody at a locked computer can answer, so the request times out.

Research date: 2026-12-07. "Unverified" marks a point that no test here confirmed.

## What is possible

| Situation | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Screen locked, you are signed in | Yes, with the service | No (see below) | Not built; X11 lockers often work already (unverified) |
| Administrator prompt (UAC) | Yes, with the service | Not applicable | Not applicable |
| Sign-in screen while you stay signed in (Switch User) | Yes, with the service | Yes, with the login window agent (unverified on a real Mac) | No |
| After a restart or a sign-out | No | No | No |
| Disk encryption unlock before boot (BitLocker PIN, FileVault) | No | No in CodeBot; macOS 26+ on Apple silicon can unlock FileVault over SSH | No |

The limit in the last two rows is the same for every OS: the app is a per-user program, and the Team API
host, the Signal connection and the WebRTC path run inside it. After a restart or a sign-out, no
CodeBot process runs, so nothing answers a remote connection. Chrome Remote Desktop solves this
with a separate host program that runs as a system service. Doing the same for CodeBot means
running the host (Team API, Signal, WebRTC) without a signed-in user. That is a much larger change and
is not part of this work.

## Windows

Facts from Microsoft documentation:

- A service runs in session 0 and cannot show or capture the user's desktop
  ([Interactive Services](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services)).
  The supported way is to start a process in the user's session with `CreateProcessAsUser`.
- The lock screen, the sign-in screen and UAC prompts are on the secure desktop (Winlogon). "Only an
  application that runs at LOCAL_SYSTEM can access the secure desktop" with desktop duplication
  ([IDXGIOutput1::DuplicateOutput](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput)).
  A normal process gets `E_ACCESSDENIED` (`0x80070005`). Sunshine prints this as
  `DuplicateOutput() test failed [0x80070005]`, which the app already shows as
  `error.remote.windowsCaptureDenied`.
- Ctrl+Alt+Del can only come from `SendSAS`, from a service, and only when the policy "Disable or enable
  software Secure Attention Sequence" allows services
  ([SendSAS](https://learn.microsoft.com/en-us/windows/win32/api/sas/nf-sas-sendsas)). Windows 10 and 11
  do not need Ctrl+Alt+Del at the lock screen unless a policy asks for it. Not built.

How Sunshine does it: `SunshineService` (`tools/sunshinesvc.cpp`) runs as LocalSystem, finds the console
session with `WTSGetActiveConsoleSessionId`, duplicates its own SYSTEM token, sets `TokenSessionId` to
that session, and starts `sunshine.exe` with `CreateProcessAsUser` on `winsta0\default`. On
`WTS_CONSOLE_CONNECT` it restarts Sunshine in the new console session. Sunshine then follows the input
desktop (`OpenInputDesktop` + `SetThreadDesktop`) and captures the secure desktop with DXGI.

What CodeBot does (`resources/remote-desktop-service/windows/RemoteDesktopService.cs`):

- The service `OpenBotCodeRemoteDesktop` runs as LocalSystem, start type "demand". It is installed in
  `%ProgramFiles%\OpenBot Code Remote Desktop` with a copy of the Sunshine runtime, so a normal user
  cannot replace the program that runs as SYSTEM. Its state folder
  `%ProgramData%\OpenBot Code\Remote Desktop` belongs to SYSTEM, admins have full control, and the
  user who turned the setting on can only read it.
- The service ACL (`sc sdset`) lets that user start and stop the service; it does not let the user
  change it.
- The app never starts Sunshine as SYSTEM with its own configuration. It starts the same program in
  "bridge" mode as the user. The bridge reads the app's `sunshine.conf` and passes only the port, the
  display, the encoder and the audio values, plus the credential hash and its own process ID, as
  service start arguments. The service checks each value against a fixed list and pattern, writes its
  own configuration with fixed file paths, and starts Sunshine in the console session as SYSTEM. A
  file path from the user (for example `log_path`) is refused, so the user cannot make SYSTEM write a
  file.
- The service stops Sunshine and itself when the bridge process ends, when the app crashes, or when
  Sunshine stops three times. It moves Sunshine to the new console session on a session switch.
- The bridge copies the Sunshine certificate to the app's state folder (the app pins it) and forwards
  the Sunshine output, so the existing diagnostics and error texts keep working.

## macOS

Facts from Apple (Developer Technical Support, forum thread
[814152](https://developer.apple.com/forums/thread/814152), and the security guide):

- A launch daemon must not do GUI work, which includes screen capture and posting events. The
  supported design for screen sharing is a daemon for the network work and a launch agent for the GUI
  work, with `LimitLoadToSessionType` set to `Aqua` and `LoginWindow` for pre-login support.
- ScreenCaptureKit works in the pre-login (`LoginWindow`) context from macOS 14.4. Earlier versions
  need `CGDisplayStream`.
- `SMAppService` was not designed to register a `LoginWindow` agent: registration fails with "Service
  cannot load in requested session" ([726864](https://developer.apple.com/forums/thread/726864)). The
  working way, which Chrome Remote Desktop and Parsec also use, is a property list in
  `/Library/LaunchAgents` (Chrome Remote Desktop: `org.chromium.chromoting`, program in
  `/Library/PrivilegedHelperTools`).
- Screen Recording and Accessibility for the app in the signed-in session need the user at the Mac
  (System Settings > Privacy & Security). MDM cannot grant Screen Recording; the user must allow it.
  For a root agent at the login window there is no user to ask; Apple's sample capture works there,
  but this was not confirmed for Sunshine (unverified).
- FileVault: before the disk is unlocked, the Mac shows a pre-boot unlock screen with no app running.
  On a Mac with Apple silicon and macOS 26 or later, "FileVault can be unlocked over SSH after a
  restart if Remote Login is turned on and a network connection is available"
  ([Apple Platform Security](https://support.apple.com/guide/security/sec8447f5049/web)). That is
  Apple's SSH, not CodeBot. `fdesetup authrestart` skips the unlock for one planned restart.
  Parsec documents that its login screen access needs FileVault off.
- The normal lock screen belongs to the signed-in session. The current app refuses a remote session
  while the Mac is locked (`error.remote.macScreenLocked`), because capture from the session does not
  give a usable lock screen. Chrome Remote Desktop moves to the login window with a private API
  (`SACSwitchToLoginWindow`); CodeBot does not use private APIs. So the plain lock screen stays out
  of reach.

What CodeBot does:

- An agent `app.openbotcode.remote-desktop.loginwindow` in `/Library/LaunchAgents` with
  `LimitLoadToSessionType = LoginWindow`. It runs a root-owned copy of Sunshine in
  `/Library/PrivilegedHelperTools/OpenBot Code Remote Desktop` with a configuration in
  `/Library/Application Support/OpenBot Code/Remote Desktop` (port 48300, loopback only). The signed-in
  session keeps using the app's own Sunshine, as before.
- The install makes the TLS certificate with `openssl` and a credential hash for a password that the
  app keeps in `remote-desktop-login-window.json` in its user data folder (mode 600).
- The install and the removal run through `osascript ... with administrator privileges`, which shows
  the standard macOS administrator prompt.
- When the console shows the login window (owner of `/dev/console` is root) and the app still runs in
  the background session (Switch User), a remote session connects to that Sunshine instead of starting
  its own. When someone signs in at the Mac, launchd stops the agent, and the session ends.

## Linux

Not built. Facts (from Sunshine's documentation and how display managers work; unverified here):

- X11: the app's Sunshine captures `DISPLAY` with X11 capture and sends input with XTest. Lockers that
  draw on the same X display (xscreensaver, light-locker, GNOME on X11) are captured, so the lock screen
  is often usable today.
- Wayland: the app does not support Wayland capture (it needs an X11 session).
- The greeter (GDM, LightDM, SDDM) runs in its own session as its own user. Reaching it needs a root
  Sunshine with KMS capture (`cap_sys_admin`) and `uinput`, and again the app is not running there.

## What the user must do

Windows, on each computer:

1. Install a release that contains the remote desktop runtime and the service program.
2. Server Settings > Remote desktop > turn on "Allow access when this computer is locked".
3. Approve the UAC prompt (an administrator account or password is needed).
4. Stay signed in to Windows (locking is fine). After a restart, sign in once at the computer.
5. When the app updates its runtime, the setting shows "Update": press it and approve UAC again.
6. To remove: turn the setting off and approve UAC. The app uninstaller also removes the service
   and its files (`codeBotRemoveLockedScreenService` in `build/installer.nsh`): it runs
   `codebot-remote-desktop-service.exe uninstall` from `%ProgramFiles%` with the administrator prompt.
   An update keeps the service. If you refuse that prompt, the service stays; remove it later from
   an administrator PowerShell:
   `& "$env:ProgramFiles\OpenBot Code Remote Desktop\codebot-remote-desktop-service.exe" uninstall`.

macOS, on each Mac:

1. Grant Screen Recording and Accessibility to the app as today (Remote desktop setup panel).
2. Turn on the setting and enter an administrator password.
3. Keep FileVault in mind: after a restart, unlock the disk at the Mac, or use Apple's SSH unlock
   (macOS 26+, Apple silicon, Remote Login on), then sign in once.
4. Use Switch User (or Fast User Switching) instead of locking when you want to reach the Mac from far
   away. The plain lock screen does not work.
5. To remove: turn the setting off and enter an administrator password. macOS has no uninstaller and
   the app has no "uninstall" command, so moving the app to the Trash keeps the helper. Turn the
   setting off first. If the app is already deleted, run in Terminal:

   ```sh
   sudo launchctl bootout loginwindow/app.openbotcode.remote-desktop.loginwindow 2>/dev/null
   sudo rm -f /Library/LaunchAgents/app.openbotcode.remote-desktop.loginwindow.plist
   sudo rm -rf "/Library/PrivilegedHelperTools/OpenBot Code Remote Desktop" \
     "/Library/Application Support/OpenBot Code/Remote Desktop"
   ```

   These are the same commands as `macUninstallScript` in
   `src/main/remote-desktop-locked-access-scripts.ts`. Without the app, the helper does nothing:
   it starts Sunshine at the login window, and Sunshine listens only on this Mac (127.0.0.1) with a
   password that only the deleted app knew.

## Open points

- Signing: the Windows release job signs nothing today (`CSC_IDENTITY_AUTO_DISCOVERY=false`, no
  Windows certificate secret), so the service program is not signed, like the app itself.
  `electron-builder.windows-signing.yml` (Azure Trusted Signing) is not used by `release.yml`. When
  Windows signing is turned on, electron-builder signs the `.exe` files that it packs, which includes
  `resources/remote-desktop-service/win32/x64/codebot-remote-desktop-service.exe` (not verified).
  Check that it is signed, because it runs as SYSTEM.
- Sunshine is GPL-3.0. The service runs Sunshine as a separate program (no linking), as the app does
  today, so the same source offer applies (`build/remote-desktop-runtime/sources`).
- Not tested on a real computer: a stream of the Windows lock screen and UAC through the service, and
  the macOS login window through the agent. The CI test installs and uses the service with a stand-in
  Sunshine in a throwaway VM.
