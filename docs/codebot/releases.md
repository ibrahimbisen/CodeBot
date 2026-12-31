# Releases through GitHub

Decision D22. The code is in `https://github.com/ibrahimbisen/CodeBot`, and the installed apps get their updates
from the GitHub Releases of that repository. The releases are made on the owner's Mac, for macOS only.

## Release from the Mac

```sh
scripts/release/mac-local.sh --publish --push --notes news.md   # the committed HEAD of this clone
scripts/release/mac-local.sh --dry-run --notes news.md          # the same build and checks, uploads nothing
```

`--publish` picks the next version (one more than the highest build number of all releases, drafts and tags), builds,
signs and checks the app, pushes the commit to `main` (`--push`, fast-forward only), makes the release with the Mac
files, sets it as Latest and waits until the update feed answers with the new version. Then Settings > Updates >
Check for updates finds it. The app is signed, not notarized, as before.

`--notes` is the news of the version. A new release does not start without it. The script puts the text into
"What's new" of the app and uses it as the text of the release page:

```md
New:
- Checker keeps an agent at work. Open the side panel of an agent chat and choose Open Checker.

Improved:
- The usage pop-up has two columns.

Fixed:
- Copy and paste work each time.

After the update:
- Update CodeBot on your other computers too.
```

- Write short, plain sentences for a user. The first sentence of an item is its title. Leave out the parts that you do
  not need. A line without a part counts as "Improved".
- `bun scripts/release/whats-new.ts check --notes news.md` shows what the window will say.
- `--no-notes` releases a version without news. The window then stays closed after the update.
- The build also adds the texts of the published releases that `whats-new-releases.json` lacks, so a user who skips
  versions sees all news. The Windows and Linux builds read the texts from the release pages. To save the texts in the
  repository, run `bun scripts/release/whats-new.ts write --version <newest version>` and commit the file.

- Everything is in `~/OBC-Dev/release` (`OBC`). Keep that folder: its cargo cache makes a small release fast. Velm is
  built again only when its pinned commit or the toolchain changes.
- The pinned Velm commit is `VELM_DEFAULT_REF` in the script. Keep it equal in `release.yml` (two jobs),
  `platform-builds.yml` and `windows-remote-host.yml`. The commit must be on GitHub (branch `velm-embed` of
  `ibrahimbisen/Velm`) before a build. The script takes the pin from the folder that it runs in, not from `--commit`.
- The default compiler settings are for a fast rebuild. `--full-optimize` uses the settings of `Cargo.toml` (smaller
  program, some minutes slower). The comment "Compiler settings" in the script has the measured numbers.
- The Mac needs the Developer ID certificate in the keychain, the updater key in `~/.tauri`, `gh` with a login, `jq`,
  Bun, Rust and the Xcode Command Line Tools. The script stops with a message when the key or the certificate is missing.
- Windows and Linux: GitHub adds them to the same release afterwards (next section). Until a build finishes, those
  apps see no update. `latest-linux.yml` stays the carried file of the old Electron apps and the Linux server script:
  the Linux build does not write it, because the desktop app has no server mode.
- The commit must contain the commit of the newest release. If not, the script stops before the build, because users
  would lose changes that they have. `--rollback` permits it.
- The script prints one warning when GitHub has no successful full test run of the commit. The release goes on. A full
  run is a run of the test workflow for all crates ("full" in the name of the test branch), with the line
  `Full test of <commit>` in its commit message.
- `bun scripts/mac-release-checks-e2e.ts` tests these two checks on a Mac with a test repository. It builds nothing.
- The script does not run while a GitHub Release run is active, or when `release.yml` starts on a push to `main`.

To let GitHub build the releases again, restore the `push` trigger in `release.yml` and raise the minor version in
`package.json`: GitHub uses its run number as the last part of the version, which is lower than the versions from the Mac.

## Windows and Linux on GitHub

`.github/workflows/platform-builds.yml` starts when the Mac release is published. It builds the Windows x64 installer
(NSIS, `windows-latest`) and the Linux x64 AppImage and `.deb` (`ubuntu-22.04`) on free runners and adds them to that
release, each with its entries (`windows-x86_64`, `linux-x86_64`, `linux-x86_64-deb`) in `tauri-latest.json`. Rules:

- The Mac release never waits for it, and it never removes, unpublishes or fails the Mac release. No required checks.
- Newest wins: each platform has its own concurrency group with cancel-in-progress. A newer release cancels the older
  build of that platform; Windows and Linux do not wait for each other. Users get the newest version that finished.
- `tauri-feed.ts publish` merges entries, in any order, and reads back (5 attempts). The files are uploaded before the
  feed entry; a failed or cancelled build deletes its own files of that version when its entry is not in the feed.
- Skipped: an older release and a release whose feed has the entry already. A release with only docs changes is built
  too: the apps read the feed of the newest release only, so without a build a user who did not install the release
  before it sees no update. Start it by hand in the Actions tab (`tag`, `platforms`, `force`) to build again.
- The release event only dispatches the workflow on `main`, so all builds share the Rust and Bun caches of `main`.
- Not code-signed. The release text gets one line: SmartScreen may warn, More info > Run anyway.
- `scripts/release/prepare-appimage.sh` runs before the Linux build. The AppImage sets variables such as
  `LD_LIBRARY_PATH` and `PYTHONHOME`. The app removes them at its start (`crates/bridge/src/app_image.rs`), so agents,
  terminals and other programs get the variables of the computer. Only the two WebKit programs need the libraries: in the
  AppImage a start script (`build/linux/webkit-program.sh`) gives them to `WebKitWebProcess.program` and
  `WebKitNetworkProcess.program`. The same script selects the GStreamer plugins that go into the AppImage. All have LGPL
  or BSD licenses. FFmpeg is not in the list, so H.264 and AAC do not play in the AppImage.
- A restart in the app gives the variables of the old AppImage to the new one, and the old AppImage stays mounted. So
  the app removes the folders of all mounted AppImages.
- To test a Linux package, build it without `--release` (the test mode must be in it), then run
  `CODEBOT_E2E_SHELL_BIN=<AppImage or /usr/bin/codebot-tauri-shell> bun scripts/linux-package-e2e.ts`. With
  `CODEBOT_E2E_UPDATE_FROM=<older AppImage>`, the test starts the older AppImage and replaces it before the restart.

## What the GitHub workflow does

The workflow `.github/workflows/release.yml` builds macOS, Windows and Linux. It runs only when you start it by hand
in the Actions tab. Only one release runs at a time; a newer push cancels the older run.

1. **Create draft release.** The job computes the version and makes a draft GitHub Release with the tag
   `v<version>`. Users do not see a draft.
2. **Build macOS, Build Windows, Build Linux.** Three jobs run at the same time on `macos-latest`,
   `windows-latest` and `ubuntu-latest`. Each job installs the dependencies with Bun 1.4.2 on its own
   system (so the native parts are the ones for that system), prepares the voice runtime and the
   Computer Use driver, runs `bun run build`, and packages with electron-builder (`--publish never`).
   Then it checks the update files (`verify:update-artifacts`) and uploads its files to the draft.
3. **Publish release.** Only when all three builds pass, the draft becomes the latest release. If one
   build fails, the draft stays a draft and the apps do not see it.

Since 2026-12-15 the Mac and Windows builds are the Rust/Tauri app. The repository variable `CODEBOT_MAC_BUILD` selects
where the Mac app is built:

- Not `local` (since 2026-12-16): the jobs **Build Velm (macOS)** and **Build macOS (Tauri)** build it on `macos-latest`.
  They check the signing identity, the Computer Use driver, the voice runtime and the update files, and add a signed DMG.
  **Publish release** waits for macOS, Windows and Linux, so users see one complete release or none.
- `local`: `scripts/release/mac-local.sh --publish v<version>` builds the Mac files on the developer's Mac and publishes the release at once, as
  Latest. It does not wait for Windows or Linux: the Windows job adds its files and its feed entry to the published
  release later, and until then the Windows app sees no update (`TargetNotFound` counts as "no update").

A change to the Mac package must go into both `release.yml` and `mac-local.sh`.

The job **Build Windows** (`windows-latest`, with **Build Velm (Windows)** in parallel) runs `tauri build
--bundles nsis --features updater`, signs the installer with the Tauri updater key (not with a Windows code-signing
certificate: SmartScreen warns once) and uploads it. Both builds add their entry (`darwin-aarch64`,
`windows-x86_64`) to the release's `tauri-latest.json` with `scripts/release/tauri-feed.ts`, which keeps the entry of
the other build, so the build that uploads second keeps both. Linux is still the Electron build.

The workflow uses the built-in `GITHUB_TOKEN`. You do not need a personal access token.

GitHub runs no checks on a push or a pull request. Run the checks on a computer before a release: the
`typecheck:*` scripts, `lint`, `check:ui`, `i18n:check`, `knip:check` and the affected tests.

## Version numbers

The version is `<major>.<minor>.<run number>`. Major and minor come from `package.json`; the patch is
the run number of the release workflow, which goes up by one for each run. Example: `package.json` has
`0.79.0` and the run number is 12, so the version is `0.79.12` and the tag is `v0.79.12`. The script
is `scripts/codebot/ci-version.ts`.

The job writes the version into `package.json` only on the build computer. It does not commit it, so
a release does not start a new release. To start a new minor version, change `package.json` to
`0.80.0` and push. The run number continues, so the next version is for example `0.80.13`, which is
newer than `0.79.12`.

## Files in each release

| System | Files |
| --- | --- |
| macOS (Apple silicon) | `CodeBot-<version>-arm64.dmg`, `CodeBot-<version>-arm64.zip`, their `.blockmap` files, `latest-mac.yml` |
| Windows (x64) | `CodeBot-<version>-x64.exe` (Tauri NSIS installer, per user), its `.sig`, `latest.yml` (download page), entry `windows-x86_64` in `tauri-latest.json` |
| Linux (x64) | `CodeBot-<version>-x86_64.AppImage` and its `.sig` (Tauri, entry `linux-x86_64`), `CodeBot-<version>-amd64.deb` (entry `linux-x86_64-deb`); `latest-linux.yml` is carried |

Each build contains the remote desktop runtime (Sunshine and Moonlight Web) in
`resources/remote-desktop-runtime/` when `native-runtime.lock.json` pins one: the programs for that system,
their GPL-3.0 licenses, the licenses of every library built into them, the corresponding source archives
and patches, and SHA-256 lists. Before
`bun run build`, each job runs `scripts/codebot/prepare-release-remote-desktop.ts`. With a pin, it downloads
only the prerelease and the files that the lock names (`remoteDesktop.artifactRelease` and
`releaseArtifacts`), stops when one SHA-256 is different, and `verify:remote-desktop-runtime` checks the
files. After packaging, `scripts/codebot/list-packaged-remote-desktop.ts` lists the packaged runtime files in
the job summary and stops the release when a program, a license or a source archive is missing.

The runtime build writes `licenses/THIRD-PARTY-LICENSES.json` and `licenses/third-party/`
(`scripts/remote-desktop-runtime-licenses.ts`). It links Sunshine with a link map, so it knows every static
library in `sunshine`: FFmpeg, x264, x265 and SVT-AV1 from the LizardByte build-deps archive (their license texts
are in `vendor/remote-desktop/licenses/ffmpeg-bundle`, taken from the commits that build-deps pins), Boost and the
Sunshine submodules from their sources, MSYS2 packages on Windows (OpenSSL, Opus, miniupnpc, MinHook, curl and
others) from `pacman`, Debian packages on Linux from `/usr/share/doc`, and Homebrew packages on macOS. For
`web-server` and `streamer` it takes every Rust crate that `cargo metadata` lists for the target (with the OpenSSL
that `openssl-src` builds), and on macOS the npm packages of the Sunshine web page. A crate or package without a
license file gets the SPDX text of its license from `vendor/remote-desktop/licenses/spdx`. The build and
`verify:remote-desktop-runtime` stop when a license is unknown, a listed file is missing, or a required one
(Boost, FFmpeg, x264, x265, SVT-AV1, moonlight-common-c, the vendored OpenSSL and, on Windows, OpenSSL, Opus and
miniupnpc) is not there.

Sunshine links FFmpeg, x264 and x265 as ready-made libraries from the LizardByte build-deps release that its
`third-party/build-deps` submodule pins. Their GPL source must ship too, so the build checks that build-deps pins the
commits in `BUILD_DEPS_SOURCES` (`scripts/remote-desktop-runtime-sources.ts`), downloads those source archives,
checks their SHA-256 and puts them in `sources/` (about 20 MB). The build scripts and patches of build-deps are in
the Sunshine source archive. `verify:remote-desktop-runtime` checks the three archives and their SHA-256, and the
package list stops the release when one is missing. When Sunshine moves to a new build-deps release, update
`BUILD_DEPS_SOURCES` with the new commits and SHA-256 values. On macOS the
list also shows the code signature of `Sunshine.app`, `web-server` and `streamer`. Without a pin the job
shows a warning and the package has no remote desktop.

The runtime that the upstream project published does not fit this repository: the mechanical rename changed
the names in the patches and in the app code (for example `/api/codebot/displays`, `CODEBOT_REMOTE_SETUP` and
the `codebot-moonlight` viewer messages), and the upstream programs use the old names. So this repository
builds its own runtime from the same Sunshine and Moonlight Web commits with its own patches (recipe 19).
To pin it the first time, see
[Build the remote desktop runtime in this repository](#build-the-remote-desktop-runtime-in-this-repository).
Intel Macs and Linux arm64 have no build yet.

## Dry run

To test a release without making one: GitHub > Actions > Release > Run workflow, choose the branch and select
**dry_run**, or

```sh
gh workflow run release.yml -R ibrahimbisen/CodeBot --ref <branch> -f dry_run=true
```

A dry run builds and packages all three systems as a release does, but it makes no draft release, uploads
nothing to Releases and does not publish. While the lock pins no runtime, add
`-f runtime_run=<run ID>` with the ID of a successful "Remote desktop runtime" run: the dry run then packages
the runtime that this run built (its workflow artifacts). The archive is checked against the SHA-256 that the
same build wrote, and against the recipe digest of the lock. It keeps the DMG, the Windows installer, the AppImage, the update
files and the list of remote desktop files as workflow artifacts for 3 days. It has its own concurrency group,
so it does not wait for a release or cancel one. It uses one run number, so the next release version skips
one number.

## Build the remote desktop runtime in this repository

`.github/workflows/remote-desktop-runtime.yml` builds Sunshine and Moonlight Web from the pinned sources and
patches on macOS arm64, macOS x64, Windows x64 and Linux x64, checks them and runs the smoke tests.

- A push to a `test/...` branch that changes the recipe (the lock file, the runtime scripts or
  `vendor/remote-desktop/`) builds and checks only. It publishes nothing.
- A push to `main` that changes the recipe, or a manual run (Actions > Remote desktop runtime > Run
  workflow), also publishes the immutable prerelease `remote-desktop-runtime-<input digest>` in this
  repository. A prerelease is not an app release: it has no `latest*.yml`, and the apps do not see it.

The first pin: after this workflow file is on `main`, the push that brings it builds and publishes the
prerelease for the current recipe. Then pin it and push the lock (the next release then contains the runtime):

```sh
gh release download remote-desktop-runtime-<input digest> -R ibrahimbisen/CodeBot --pattern remote-desktop-runtime-manifest.json
bun scripts/pin-remote-desktop-runtime.ts remote-desktop-runtime-manifest.json
bunx biome check --write native-runtime.lock.json
```

To change a patch later (for example for sound), increase `remoteDesktop.recipeVersion`, start the workflow by
hand on your branch, and pin its result on the same branch before you merge, because the release jobs stop
when a pinned lock does not match:

```sh
gh workflow run remote-desktop-runtime.yml -R ibrahimbisen/CodeBot --ref <branch>
gh release download remote-desktop-runtime-<input digest> -R ibrahimbisen/CodeBot --pattern remote-desktop-runtime-manifest.json
bun scripts/pin-remote-desktop-runtime.ts remote-desktop-runtime-manifest.json
```

The pin step writes this repository's name and the new SHA-256 values into `native-runtime.lock.json`.
A manual run needs the workflow file on `main` first.

## Signing of the bundled programs

- macOS: with the signing secrets, electron-builder signs every program in `remote-desktop-runtime`
  (`Sunshine.app` with its libraries, `web-server`, `streamer` and their libraries) with the same Developer ID
  and the hardened runtime, and uses `build/entitlements.mac.inherit.plist`. They need no extra entitlement:
  Screen Recording and Accessibility are privacy permissions that the user gives in System Settings. The
  bundled libraries have the same team ID, so library validation passes. Notarization also covers them; it
  needs the `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD` and `APPLE_TEAM_ID` secrets, and the first two are not
  set today. Without a Developer ID signature each update has a new code identity, so macOS can ask again for
  Screen Recording and Accessibility after an update.
- Windows: the builds are not signed (see [unsigned-builds.md](unsigned-builds.md)). `sunshine.exe`,
  `web-server.exe` and `streamer.exe` are installed by the installer, so they have no download mark and
  SmartScreen does not stop them. Windows Firewall can ask once whether `streamer.exe` may use the network.
- Linux: AppImages are not signed. The runtime needs the system libraries that
  `scripts/hosting/packages.txt` lists under "The remote desktop runtime".

## macOS signing

Without signing secrets the macOS app is not signed (`CSC_IDENTITY_AUTO_DISCOVERY=false`) and the
release is still published. To sign and notarize it, add these repository secrets (Settings > Secrets
and variables > Actions):

| Secret | Content |
| --- | --- |
| `CSC_LINK_BASE64` | Your Developer ID Application certificate as a `.p12` file, in base64 (`base64 -i cert.p12`) |
| `CSC_KEY_PASSWORD` | The password of that `.p12` file |
| `APPLE_ID` | The Apple ID e-mail of your developer account |
| `APPLE_APP_SPECIFIC_PASSWORD` | An app-specific password of that Apple ID |
| `APPLE_TEAM_ID` | Your Apple team ID |

With the first two the app is signed. With all five it is also notarized. Windows and Linux builds are
not signed (see [unsigned-builds.md](unsigned-builds.md)).

## Make a release by hand

- Run the workflow again: GitHub > Actions > Release > Run workflow (branch `main`). It makes a new
  version with the next run number.
- If a build failed, choose "Re-run failed jobs". The build uploads its files to the same draft again,
  and the release is published when all builds pass.
- To build on your own computer without GitHub, see the one-command release in
  [updates.md](updates.md) (`bun run release:codebot`).

## How users get updates

The installed app reads `latest.yml`, `latest-mac.yml` or `latest-linux.yml` from
`https://github.com/ibrahimbisen/CodeBot/releases/latest/download/`. GitHub sends that address
to the files of the latest published release, so the app needs no GitHub account and no API call.
The app checks 12 seconds after start and then every hour. On Windows and Linux it downloads the new
version and shows "Restart to update".

A macOS app without a Developer ID signature cannot install an update by itself. It shows the new
version, and Download opens the release page in the browser. Install the new DMG by hand.

To use your own update server instead, enter its URL in Settings > Updates > Update server (see
[updates.md](updates.md)). Leave the field empty to use GitHub again.

The repository name is in one place: `packages/contracts/src/release-repository.ts`. The build wrapper
`scripts/codebot/electron-builder.ts` writes the feed URL into the app when `CODEBOT_UPDATE_URL` is not
set.
