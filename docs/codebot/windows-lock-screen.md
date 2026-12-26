# Lock screen, sign-in screen and admin prompts of a Windows host

The owner of a Windows 11 PC can see and control its lock screen and its admin prompts (UAC) in a remote
session, and can send Ctrl+Alt+Del. The part is off until the user turns it on in the app on that PC.
Code: `crates/lock-screen` (service, desktop helper, pipe, setup), `crates/host/src/remote_screen.rs` (session
rules), `crates/tauri-shell/src/remote_screen_windows.rs` (the app side).

## Why a service

Windows shows the lock screen, the sign-in screen and UAC prompts on the secure desktop (`winsta0\Winlogon`).
Only a program with SYSTEM rights in the console session can read it or send input to it. Ctrl+Alt+Del needs
`SendSAS`, which only a service can call, and only when a Windows policy allows it.

The old service of the Electron app (`resources/remote-desktop-service/windows`) is not used. It ran all of
Sunshine as SYSTEM: a large network server with a local port, a password file and the full desktop. The new
part has no network code, no port, no password and no access to the normal desktop. Three ideas of the old
service stay: the program is in Program Files, it starts only on demand, and it moves its own SYSTEM token to the
console session.

## Parts

| Part | Runs as | Does |
|---|---|---|
| CodeBot app | the user | Keeps the encrypted connection and all session rules. Opens the pipe only while the owner's session needs the secure desktop, or to send Ctrl+Alt+Del. |
| `codebot-lock-screen-service.exe service` | SYSTEM, session 0 | Owns the pipe `\\.\pipe\codebot-lock-screen`, checks the caller, checks each message, sends Ctrl+Alt+Del, starts the helper. Stops 60 seconds after its last use. |
| `codebot-lock-screen-service.exe desktop` | SYSTEM, all other privileges removed, console session | Runs on the Winlogon desktop only. Takes pictures and plays the mouse and the keyboard. Shows the sign. Ends when the secure desktop goes away or the pipe closes. |
| `codebot-lock-screen-service.exe install`, `remove` | administrator, after the Windows prompt | Installs or removes the part. |

Windows refuses `SendInput` from a thread whose desktop is not the desktop that has the input. The helper stays on
the Winlogon desktop, so it cannot control the normal desktop or a program that runs as administrator there. Such a
program (for example Task Manager) takes no input from the remote session, because Windows does not let a normal
program send input to it. The part does not do it either: each program of the user could then control a program with
administrator rights without a prompt on the screen. It
also checks the name of the input desktop before each picture and each input.

## Messages of the pipe

A message is one byte for the kind, four bytes for the length and the content. The service closes the pipe at the
first unknown kind, wrong length or wrong content.

| From the app | Content | Limit |
|---|---|---|
| Hello | protocol version | 2 bytes |
| Watch | number of the display, largest width | 4 bytes |
| Input | one mouse, key or text input of `remote-desktop-input.md`, as JSON | 16 KiB |
| Release | none: lets go of all keys and buttons | 0 |
| Ctrl+Alt+Del | none | 0 |
| Seen | none: the last picture arrived, send the next one | 0 |

| To the app | Content |
|---|---|
| Ready | protocol version |
| Picture | width, height, JPEG |
| Gone | the secure desktop is not shown now |
| Refused | a fixed number for the reason |
| Stop | a person clicked the sign on the secure desktop |

No message has a path, a program, a command, a file or a setting.

## How it is tested

| Test | Where |
|---|---|
| Messages, limits, caller rules, access lists, policy value | `cargo test -p codebot-lock-screen` |
| Owner only, change of desktop on one connection, Ctrl+Alt+Del, no monitor, stop button | `cargo test -p codebot-host --lib remote_screen` |
| Install, refuse wrong callers, see and unlock the lock screen, answer an admin prompt, remove | `scripts/windows-lock-screen-e2e.ps1` on the GitHub Windows runner |
| App installer and uninstaller with the part | `scripts/windows-lock-screen-uninstall-e2e.ps1` on the runner |

## Who may connect

The service accepts a connection only when all of these are true:

1. The caller is on this computer (the pipe refuses remote clients and the NETWORK group).
2. The caller runs as the Windows user who turned the part on. The access list of the pipe has only SYSTEM and
   this user.
3. The program file of the caller is the `codebot-tauri-shell.exe` whose path was recorded at the installation.
4. The file is the recorded one (unsigned app: its SHA-256; signed app: a valid signature of the recorded
   publisher), or the signed list of a release names it (see [Updates](#updates-of-the-part)). The app's folder has no
   `.dll` file, `.local` folder or `.manifest` file that the signed list does not name.
5. The console session shows the same user, or nobody is signed in there. Another user's lock screen and prompts
   are never shown.
6. No other connection is open.

The app checks the other side too: the pipe must belong to SYSTEM. If not, the app sends nothing. Thus another
program cannot open a false pipe and read the password.

The service listens only while it runs. The user may start it, but may not stop or change it.

## Updates of the part

The Windows build makes `app-release.json` with the version and the SHA-256 of the app and of the service program,
and signs it with the key of the app updater (minisign) as `app-release.json.sig`
(`scripts/release/windows-helper-list.ts`, run before the bundling). The service has the public key in its program.
The hash does not count the three letters of the bundle type that Tauri changes in the app during the bundling.

When a caller connects, the service reads the two files from the folder of the recorded app. It accepts the caller
when the signature is good, the hash is the one of the running program, and the version is not older than the newest
one that it accepted. If the list names another service program, the service copies it to its own folder, checks the
copy, starts it once with `check`, puts it in place and stops. The app starts it again. The app connects once at its
start, so this needs no action of the user.

- The version that is installed now is always accepted.
- A file is read only when its path has no link and no other program has it open to change it.
- The running program must be the file at the recorded path. A program that is moved away, with the app put in its
  place, is refused.
- A build without a signed list (a test build) needs "Update" with an administrator, as before.
- "Update" with an administrator sets the newest accepted version back to the one of the installed app.

The part that is installed before this change does not know signed lists. It needs "Update" one time.

## Session rules (in the app)

- Only a session of the **owner** of the computer gets pictures of the secure desktop, can send input to it, and
  sees Ctrl+Alt+Del in the menu. An admin, a member or a guest gets a text, also when that person may control the
  normal desktop. The local test session does not get it.
- "Who may control", "Ask on this computer", the viewer limit and the stop button work as before. The end of a
  session closes the pipe, and the helper ends.
- Sign: on the normal desktop the tray sign stays as it is. The secure desktop shows "CodeBot: remote control is on.
  Click here to stop." A click ends all remote sessions.
- A change between the normal and the secure desktop keeps the connection. The viewer gets H.264 on the normal
  desktop and JPEG pictures (at most 12 each second) on the secure one.

## Threats

| Threat | Answer | What remains |
|---|---|---|
| A person on the network reaches the service. | No network port. The pipe refuses remote clients. | Nothing known. |
| A guest, member or admin of the team controls the lock screen. | The rule "owner only" is in the host and is tested. | A stolen owner account. The Windows password is still needed at the lock screen, but not for a UAC prompt of an administrator account. |
| Another Windows user on the PC uses the part. | Access list of the pipe, and rule 5. | Administrators can do all things on the PC already. |
| A harmful program of the same user uses the part. | Rules 3 and 4. A copied or changed program is refused and the refusal is in the Windows event log. | **This risk remains, see below.** |
| A caller makes the service run a program or write a file. | No message has a path or a command. The service starts only its own file from Program Files with the fixed word `desktop`. | An error in the service itself. It is written in Rust and has a small message set. |
| A caller sends broken messages. | Fixed limits, unit tests. The helper that reads the content has no extra privileges. | As above. |
| A false pipe gets the typed password. | The app checks that SYSTEM owns the pipe. | Nothing known. |
| The password is stored or logged. | Keys go from memory to `SendInput`. No log line has an input or its length. Errors have fixed texts. | Windows can write memory to its page file, as for each program. |
| A program replaces the service file. | The file is in Program Files. Only administrators and the service can change it. The service takes a new file only from a signed list. | The first installation copies the file from the app's folder, see below. |
| A program offers an older or false release. | Signature of the list, hash of each file, and no version older than the newest accepted one. | A person who has the release signing key can give the service a new program, which runs as SYSTEM with no Windows prompt. |
| A false library file is loaded with the service program. | The program loads its libraries only from the Windows system folder. | Nothing known. |
| The owner unlocks the PC, ends the session, and the PC stays open. | The viewer has Ctrl+Alt+Del > Lock. | The user must lock the PC before they end the session. |
| A person at the PC does not know about the control. | Sign on the secure desktop, tray sign, event log lines at the start and at the end. | Windows can draw its own screen above the sign. |
| Windows Ctrl+Alt+Del policy. | The installation sets "Software Secure Attention Sequence" to allow services, keeps the old value and puts it back at the removal. | While the part is on, other SYSTEM services can send Ctrl+Alt+Del too. |

### The risk that remains

Windows does not protect a program from other programs of the same user. A harmful program that already runs as
the user can put its own code into the CodeBot app while the app runs, or make Windows load its code into the app
with settings of the user. The service then sees the correct app. Such a program can press Yes in an admin prompt of an
administrator account and thus get administrator rights without a question. It does not know the password, but the
keys that the owner types from the Mac go through the app, so it can read a password that is typed in this way. The agents that run on that PC are programs of
the same user too.

The checks of the path, the hash and the signature stop simple misuse. They do not stop such a program.

The folder of the app is open to the user. The first installation copies the service file from that folder, so a
harmful program could change the file just before the admin prompt. Later updates of the service do not have this gap.

To make the risk smaller:

- Windows can ask for the password in each admin prompt, not only for Yes: registry value
  `ConsentPromptBehaviorAdmin` = 1. Then the program cannot answer a prompt until the owner types the password from the
  Mac in a session.
- A signed app in a folder that only administrators can change closes the simple attacks on files.
- A full answer needs a key in the viewer on the Mac that signs each input, and a service that checks it. The app on the
  PC then only passes the messages on. This is not built: it needs a new version of the viewer too.

## Turn on and remove

Server Settings > Remote desktop > "Allow access when this computer is locked" on that PC. Windows asks for an
administrator. The installation:

1. copies the program to `%ProgramFiles%\CodeBot Lock Screen`,
2. writes `allowed.json` there (the user, the app, its hash or publisher, the old policy value),
3. makes the service `CodeBotLockScreen` (start on demand) with a narrow access list,
4. sets the Ctrl+Alt+Del policy.

The same switch removes all of it. The uninstaller of the app also removes it and shows the Windows prompt.

## No monitor

The helper uses GDI, which reads the picture that Windows makes and needs no monitor. When GDI gives a black picture or
none, it uses Desktop Duplication. The helper wakes the display at its start and keeps it awake while it runs.

<a id="before-sign-in"></a>

## Access before sign-in

A second switch, "Allow access before sign-in", off by default. It needs the first switch. With it, the owner can
reach the PC after a restart or a sign-out, see the sign-in screen and sign in from there.

| Part | Runs as | Does |
|---|---|---|
| `codebot-lock-screen-service.exe service` | SYSTEM | Now starts with Windows. Starts the second service only while the console shows nobody and the owner has no Windows session, and stops it else. It still has no network code. |
| `codebot-before-sign-in.exe`, service `CodeBotBeforeSignIn` | its own account `NT SERVICE\CodeBotBeforeSignIn`, one privilege (walk folders) | The host of `crates/preboot-host`: the encrypted connection and the remote screen. It gets the sign-in screen from the pipe of the first service. |

The host before sign-in answers only the routes of the remote screen. It has no agents, files, terminals, settings or
clipboard. Only a signed ticket of the owner gives a session. After the sign-in the app is the host again: it must
start at sign-in, so the switch also turns on "Open at login". The connection ends at this change, and the viewer
connects again.

### The secret

The host needs the host credential of this one server, the key pair of the server and the owner's record. It gets no
account session and no password. The file is in `%ProgramFiles%\CodeBot Lock Screen\before-sign-in\record.json`.
Only SYSTEM, administrators and the service `CodeBotBeforeSignIn` can read it. Users cannot read it. DPAPI with machine
scope is not used: each program on the PC can decrypt such data, thus the access list is the protection in both cases.

The app writes the file to its data folder for the moment of the administrator prompt, and then deletes it. The request
to the administrator has the SHA-256 of the file, and the installed service program takes no other file. It takes the
second program from the folder of the recorded app; with a signed release, only the program of the signed list.

To remove it, turn the switch off. This removes the service, the file and the program. The first switch and the
uninstaller of the app do the same. This does not change the host credential or the key, so a copy of the file made
earlier still works. To make the host credential useless, remove the server from the account. That works also while the
PC is off. To sign out of the app does not remove the access: the owner can still reach the PC before sign-in.

"Update" shows when the server, its key or its credential is not the one of the file any more, or when "How devices
connect" was changed. The file holds that choice: with "Private network" the host before sign-in uses only addresses
of private networks and no relay server.

### Threats of access before sign-in

| Threat | Answer | What remains |
|---|---|---|
| A person on the network attacks the host. | The host is not SYSTEM. It listens on 127.0.0.1 only. A session needs a ticket that the account service signed for the owner. | An error in the host gives the attacker the sign-in screen and its keyboard, and the secret above. The attacker still needs the Windows password. |
| A program of a user reads the secret. | Access list of the folder. No other copy of the file is made in Program Files. | Administrators can read it. A copy of the disk can be read without BitLocker. |
| A program of a user gets SYSTEM through the new parts. | SYSTEM reads the file only at the setup, and copies it. The first service starts only fixed names. The pipe admits the second service by its account and its program file. | The first installation copies the programs from the app's folder, which the user can change. |
| A program of the same user changes the setup file or the second program before the administrator prompt. | The elevated program is the installed one. It checks the SHA-256 of the file and, with a signed release, of the program. | A program that controls the app can write the request itself (see above). |
| A person takes the secret. | It is good for this one server only, not for the account. | Until the server is removed from the account, the person can pretend to be this computer, also to show a false sign-in screen that takes the password, and can use what the account service lets the host of this server do: spend the credits of the server, publish its websites and make its webhook and chat routes. |
| A person at the PC does not know about the control. | The sign on the sign-in screen. A click ends the control, and the owner gets no new session for 30 seconds, as in the app. | As above. |

### Not covered

- A PC that is off or asleep, or that waits for a BitLocker PIN.
- A Wi-Fi network that Windows saved for one user only: the PC has no network before that user signs in.
- A second person who is signed in: the console shows their session, and it is never shown.
- Programs that run as administrator on the normal desktop (for example Task Manager) take no input.
