# Remote desktop of a Linux host

The app shows the X11 display that it runs on: the screen, the mouse, the keys and the text clipboard. A Wayland
session is not shown. Code: `crates/screen-x11`, `crates/tauri-shell/src/remote_screen_linux`.

## The two switches

Server Settings > Remote desktop. Both are off after an installation and after an update.

- "Allow remote desktop on this computer" (file `remote-screen-share` in the app's data folder). While it is off, no
  picture, input or clipboard leaves the computer; the viewer reads why. The owner can turn it on at the computer or
  from another computer. Who then gets in follows the remote control setting of the server (the owner by default).
- "Allow access before sign-in", inside the first one. Only at the computer itself.

## Access before sign-in

"Allow access before sign-in" writes the systemd user unit
`~/.config/systemd/user/codebot-desktop.service` and turns lingering on for the user. It needs no root and installs
no program. It needs `Xvfb` and one of `startxfce4`, `openbox-session`, `openbox`, `fluxbox`, `icewm-session`
(Debian: `sudo apt install xvfb xfce4`).

This starts the whole app before anybody signs in, with its agents and routines, not only remote desktop as on
Windows and the Mac.

After a restart the unit starts `codebot --virtual-desktop`. The app starts `Xvfb` and the desktop, and then runs as
usual in it. It does not start while the user has a graphical session. Turning the switch off removes the unit, and
lingering if CodeBot turned it on. A service that runs keeps running until the next restart.

After an update or a restart in the app, systemd starts the service again: the app ends with exit code 75, and the
unit has `Restart=on-failure`. The app starts no new process itself there, because systemd ends all processes of the
unit when the app ends. If the switch was turned off while the service ran, systemd does not start it again.

The virtual desktop has no graphics card. The app keeps the blur and the ambient motion off there, also in the dock
and the Dynamic Island, and stops the spinners and the seconds counter after 30 seconds without input. This is also so
in every other session on Linux where the app cannot use a graphics card.

## Threats

| Threat | Answer | What remains |
|---|---|---|
| Another user of the computer connects to the virtual display. | The X server has a cookie file that only the user can read, and it listens on no network. A test checks that a program without the cookie is refused. | root can do all things. |
| Someone controls the computer through remote desktop. | The session rules of the host: the owner only, unless the owner allows others. | A stolen owner account gives the screen of the user. |
| The sign-in of CodeBot must work without a keyring. | The app's key file `secret-storage.key` (only the user can read it). | A copy of an unencrypted disk can read it. |

## Not tested

- A real computer after a restart, and the desktop programs of a real distribution.
- A CodeBot sign-in that was saved with a keyring, read after a restart without one. Sign in once more in the virtual
  desktop if CodeBot asks.
