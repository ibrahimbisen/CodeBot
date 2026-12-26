# CodeBot Lock Probe

One test on the Mac that you control from far away: can an app of the logged-in user see and type on its lock screen?
If yes, CodeBot itself can do it and needs no helper with more rights.

## Run it (at that Mac)

1. Build it on that Mac, from the repository folder: `tools/mac-lock-probe/build.sh`
   (needs the Xcode command line tools). Or copy a built app to that Mac.
2. Open `~/CodeBot-lock-probe-app/CodeBot Lock Probe.app`.
3. macOS asks for two permissions. Turn on "CodeBot Lock Probe" in System Settings > Privacy & Security, in
   "Screen & System Audio Recording" and in "Accessibility". Open the app again.
4. Click Start. Lock the screen (Control + Command + Q). Do not touch the Mac for 3 minutes. Then unlock it.
5. A window shows the result. The folder `~/CodeBot-lock-probe` opens: `RESULT.txt`, `log.txt` and pictures of the
   lock screen. The pictures show your user name and wallpaper.

A copied app that is not notarized is blocked at the first start: System Settings > Privacy & Security > "Open Anyway".

The probe types a few letters into the password field and deletes them. It never presses Return, sends nothing over the
network and installs nothing.

## Remove it

```sh
rm -rf ~/CodeBot-lock-probe-app ~/CodeBot-lock-probe
tccutil reset ScreenCapture com.codebot.lockprobe
tccutil reset Accessibility com.codebot.lockprobe
```

Remove a copied app too.
