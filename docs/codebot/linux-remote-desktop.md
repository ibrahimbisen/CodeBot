# Remote desktop of a Linux host

The app shows the X11 display that it runs on: the screen, the mouse, the keys and the text clipboard. A Wayland
session is not shown. Code: `crates/screen-x11`, `crates/tauri-shell/src/remote_screen_linux`.

## Access before sign-in

Server Settings > Remote desktop > "Allow access before sign-in", off by default. It writes the systemd user unit
`~/.config/systemd/user/codebot-desktop.service` and turns lingering on for the user. It needs no root and installs
no program. It needs `Xvfb` and one of `startxfce4`, `openbox-session`, `openbox`, `fluxbox`, `icewm-session`
(Debian: `sudo apt install xvfb xfce4`).

After a restart the unit starts `codebot --virtual-desktop`. The app starts `Xvfb` and the desktop, and then runs as
usual in it. It does not start while the user has a graphical session. Turning the switch off removes the unit, and
lingering if CodeBot turned it on. A service that runs keeps running until the next restart.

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
