#!/bin/bash
# Builds the macOS release of CodeBot (the Rust/Tauri app) on this Mac instead of GitHub. It does what the
# CI jobs `build-velm-macos` and `build-macos-tauri` of .github/workflows/release.yml do, then packages with
# scripts/package-tauri-mac.ts (the same script as CI).
#
#   scripts/release/mac-local.sh --dry-run --version 0.80.9999 [--commit <sha>]
#       Build and check only. Files go to $OBC/build/out/<version>/. Nothing is uploaded.
#   scripts/release/mac-local.sh --publish v0.80.123 [--commit <sha>] [--no-wait-timeout]
#       Build (or reuse the checked files of the same commit), upload the Mac files to the draft release of that tag,
#       wait until its Windows files are there (Linux is not waited for), then publish the draft. The version is the tag
#       without "v". tauri-latest.json is merged, not replaced (scripts/release/tauri-feed.ts): the Windows CI job adds
#       its windows-x86_64 entry the same way, so the build that uploads second keeps both entries.
#       The commit defaults to the commit the draft release points to.
#   scripts/release/mac-local.sh --clean [--all]
#       Delete the worktrees, the cargo target dirs and the temp files in $OBC/build. --all also deletes build/out.
#
# One run at a time: every mode takes the lock $OBC/tmp/locks/mac-local.lock (pid, mode, version, commit, start).
# A second run waits for it and prints the holder. MAC_LOCAL_NO_WAIT=1 stops with exit code 75 instead. A lock of a
# dead process is removed automatically. MAC_LOCAL_LOCK_TEST=<seconds> only takes the lock, sleeps and exits (test).
#
# The DMG (CodeBot-<version>-arm64.dmg) is made from the signed app with hdiutil and signed with the same identity.
# Everything lives in $OBC (default ~/OBC-Finish). To remove it all: scripts/release/mac-local.sh --clean --all
# Signing: Developer ID Application, by SHA-1 identity (two certificates share the name). Signed only, not notarized
# (same as CI today). The updater key is read from ~/.tauri here and goes only to the environment of `tauri build`.
# This script never turns on `set -x` and never prints the key or its password.
set -euo pipefail
set +x

OBC="${OBC:-$HOME/OBC-Finish}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REPOSITORY="ibrahimbisen/CodeBot"
REMOTE="codebot"
VELM_DEFAULT_REF="5c8f72173f018799bfaf9cf62f72fef5ac2069b2"   # keep equal to build-velm-macos in release.yml
SIGNING_IDENTITY="${CODEBOT_SIGNING_IDENTITY:-E8F7BB41EE6B60F8B9812E30831D9770344D7EFD}"
TEAM_ID="PBF542K4U3"
TAURI_CLI_VERSION="2.13.0"
KEY_FILE="$HOME/.tauri/openbot-code-updater.key"
PUBKEY_FILE="$KEY_FILE.pub"
JOBS="${CODEBOT_BUILD_JOBS:-8}"            # 12 cores: leave 4 free
WAIT_LIMIT_MIN="${CODEBOT_WAIT_LIMIT_MIN:-120}"

BUILD="$OBC/build"
APP_SRC="$BUILD/src/app"
VELM_SRC="$BUILD/src/velm"
TARGET="$BUILD/target"
WORK="$BUILD/tmp"

mode=""; version=""; commit=""; tag=""; clean_all=0
usage() { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) mode=dry ;;
    --publish) mode=publish; tag="${2:-}"; shift ;;
    --clean) mode=clean ;;
    --all) clean_all=1 ;;
    --version) version="${2:-}"; shift ;;
    --commit) commit="${2:-}"; shift ;;
    -h|--help) usage ;;
    *) echo "Unknown option: $1" >&2; usage ;;
  esac
  shift
done
[ -n "$mode" ] || [ -n "${MAC_LOCAL_LOCK_TEST:-}" ] || usage

die() { echo "mac-local: $*" >&2; exit 1; }

# ---- lock: one run at a time ------------------------------------------------------------------------------------
# All runs share $BUILD/src/app, $BUILD/target and $BUILD/tmp. On 2026-12-12 a release build checked out the shared
# source folder while a test build compiled it, and the test build failed. Own source folders per build would not be
# enough (the cargo target dir, the bundle path and TMPDIR are shared too, and a cold target dir costs a full
# compile), so every run holds this lock from before it touches $BUILD until its files are uploaded.
# mkdir is atomic; the same style as $OBC/tools/heavy.sh.
LOCK_DIR="$OBC/tmp/locks/mac-local.lock"
LOCK_HELD=0
lock_holder() { # one line about the holder
  local f out=""
  for f in pid mode version commit started; do out="$out $f=$(cat "$LOCK_DIR/$f" 2>/dev/null || echo '?')"; done
  echo "${out# }"
}
lock_clear_stale() {
  [ -d "$LOCK_DIR" ] || return 0
  local p; p="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
  if [ -z "$p" ]; then
    # A new holder writes its pid right after mkdir; only a lock without a pid for over a minute is stale.
    if [ -n "$(find "$LOCK_DIR" -maxdepth 0 -mmin +1 2>/dev/null)" ]; then
      echo "mac-local: removing a stale lock without a pid." >&2; rm -rf "$LOCK_DIR"
    fi
    return 0
  fi
  if ! kill -0 "$p" 2>/dev/null; then
    echo "mac-local: removing a stale lock ($(lock_holder))." >&2; rm -rf "$LOCK_DIR"
  fi
}
lock_release() {
  if [ "$LOCK_HELD" = 1 ] && [ "$(cat "$LOCK_DIR/pid" 2>/dev/null || true)" = "$$" ]; then rm -rf "$LOCK_DIR"; fi
  LOCK_HELD=0
}
lock_take() { # <mode> <version> <commit>
  mkdir -p "$(dirname "$LOCK_DIR")"
  local waited=0
  while :; do
    lock_clear_stale
    if mkdir "$LOCK_DIR" 2>/dev/null; then
      LOCK_HELD=1
      trap 'lock_release' EXIT
      trap 'lock_release; exit 130' INT
      trap 'lock_release; exit 143' TERM
      echo "$$" > "$LOCK_DIR/pid"
      printf '%s\n' "$1" > "$LOCK_DIR/mode"; printf '%s\n' "$2" > "$LOCK_DIR/version"; printf '%s\n' "$3" > "$LOCK_DIR/commit"
      date '+%Y-%m-%d %H:%M:%S' > "$LOCK_DIR/started"
      [ "$waited" = 0 ] || echo "mac-local: got the lock after waiting $(( ($(date +%s) - waited) / 60 )) min." >&2
      return 0
    fi
    if [ "${MAC_LOCAL_NO_WAIT:-0}" = 1 ]; then
      echo "mac-local: another run holds $LOCK_DIR ($(lock_holder)). MAC_LOCAL_NO_WAIT=1, so this run stops." >&2
      exit 75
    fi
    if [ "$waited" = 0 ]; then
      waited="$(date +%s)"
      echo "mac-local: another run holds $LOCK_DIR ($(lock_holder)). Waiting (MAC_LOCAL_NO_WAIT=1 stops instead)..." >&2
    fi
    sleep "${MAC_LOCAL_LOCK_POLL:-10}"
  done
}

if [ -n "${MAC_LOCAL_LOCK_TEST:-}" ]; then
  lock_take lock-test "${version:-none}" "${commit:-none}"
  echo "mac-local: lock-test pid $$ holds the lock; sleeping ${MAC_LOCAL_LOCK_TEST}s."
  sleep "$MAC_LOCAL_LOCK_TEST"
  echo "mac-local: lock-test pid $$ done."
  exit 0
fi

# ---- clean ----------------------------------------------------------------------------------------------------
if [ "$mode" = clean ]; then
  lock_take clean none none
  for pair in "$REPO_ROOT:$APP_SRC" "$OBC/velm:$VELM_SRC"; do
    git -C "${pair%%:*}" worktree remove --force "${pair#*:}" 2>/dev/null || true
    git -C "${pair%%:*}" worktree prune
  done
  rm -rf "$BUILD/src" "$TARGET" "$WORK"
  if [ "$clean_all" = 1 ]; then rm -rf "$BUILD/out"; fi
  rmdir "$BUILD" 2>/dev/null || true
  echo "Cleaned $BUILD (all=$clean_all)."
  exit 0
fi

# ---- input checks ---------------------------------------------------------------------------------------------
case "$OBC" in "$HOME"/*) ;; *) die "OBC must be under \$HOME." ;; esac
if [ "$mode" = publish ]; then
  case "$tag" in v[0-9]*.[0-9]*.[0-9]*) ;; *) die "--publish needs a tag like v0.80.123." ;; esac
  [ -z "$version" ] || [ "$version" = "${tag#v}" ] || die "--version and --publish tag disagree."
  version="${tag#v}"
  command -v gh >/dev/null || die "gh is not installed."
  is_draft="$(gh release view "$tag" --repo "$REPOSITORY" --json isDraft --jq .isDraft)" || die "No release $tag."
  [ "$is_draft" = true ] || die "Release $tag is not a draft."
  if [ -z "$commit" ]; then commit="$(gh release view "$tag" --repo "$REPOSITORY" --json targetCommitish --jq .targetCommitish)"; fi
fi
[ -n "$version" ] || die "--version is needed (for example 0.80.9999)."
printf '%s' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[1-9][0-9]{0,8}$' || die "Version $version is not major.minor.build."
build_number="${version##*.}"
[ -n "$commit" ] || commit="$(git -C "$REPO_ROOT" rev-parse HEAD)"
if ! git -C "$REPO_ROOT" cat-file -e "$commit^{commit}" 2>/dev/null; then
  git -C "$REPO_ROOT" fetch "$REMOTE" "$commit" || die "Commit $commit is not here and not on $REMOTE."
fi
commit="$(git -C "$REPO_ROOT" rev-parse "$commit^{commit}")"
velm_ref="${VELM_REF:-$VELM_DEFAULT_REF}"
printf '%s' "$velm_ref" | grep -Eq '^[0-9a-f]{40}$' || die "VELM_REF must be a full 40-character commit SHA."

free_gb="$(df -g "$OBC" | awk 'NR==2{print $4}')"
[ "${free_gb:-100}" -ge 25 ] || die "Only ${free_gb} GB free; refusing to build."
for f in "$KEY_FILE" "$PUBKEY_FILE"; do [ -r "$f" ] || die "Missing $f."; done
PASSWORD_FILE=""
for f in "$KEY_FILE.password" "${KEY_FILE%.key}.password"; do [ -r "$f" ] && PASSWORD_FILE="$f" && break; done
[ -n "$PASSWORD_FILE" ] || die "Missing the updater key password file."

lock_take "$mode" "$version" "$commit"
OUT="$BUILD/out/$version"
mkdir -p "$BUILD" "$WORK"

# ---- environment: every cache and temp file stays in $OBC -------------------------------------------------------
. "$OBC/tools/env.sh"
export CARGO_BUILD_JOBS="$JOBS"
export TMPDIR="$WORK"
export PATH="$HOME/.cargo/bin:$HOME/.bun/bin:$HOME/.nvm/versions/node/v24.22.2/bin:$CARGO_HOME/bin:$PATH"
export RUSTUP_TOOLCHAIN="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$REPO_ROOT/rust-toolchain.toml")"
[ -n "$RUSTUP_TOOLCHAIN" ] || die "No channel in rust-toolchain.toml."
# Xcode 27.2's linker writes broken binaries ("mis-aligned LINKEDIT string pool"), so use the Command Line Tools
# by default. MAC_LOCAL_USE_XCODE=1 keeps the caller's DEVELOPER_DIR / xcode-select. System xcode-select is untouched.
if [ "${MAC_LOCAL_USE_XCODE:-0}" != 1 ] && [ -d /Library/Developer/CommandLineTools ]; then
  export DEVELOPER_DIR=/Library/Developer/CommandLineTools
fi
TOOLCHAIN="$(xcrun --find ld 2>/dev/null || echo unknown) ($(xcrun ld -v 2>&1 | head -n1 || true))"
echo "Toolchain: DEVELOPER_DIR=${DEVELOPER_DIR:-<xcode-select>} linker=$TOOLCHAIN"
# Clear the cargo cache when it was built by another toolchain.
mkdir -p "$TARGET"
if [ "$(cat "$TARGET/.toolchain" 2>/dev/null || true)" != "$TOOLCHAIN" ]; then
  echo "Toolchain changed: clearing $TARGET"
  rm -rf "$TARGET/app" "$TARGET/velm"
  printf '%s\n' "$TOOLCHAIN" > "$TARGET/.toolchain"
fi
NICE=(nice -n 10)

# ---- step timing ------------------------------------------------------------------------------------------------
TIMINGS=()
STEP_NAME=""; STEP_START=0
step() {
  step_end
  STEP_NAME="$1"; STEP_START="$(date +%s)"; echo; echo "=== $1 ($(date +%H:%M:%S))"
}
step_end() {
  if [ -n "$STEP_NAME" ]; then
    local s=$(( $(date +%s) - STEP_START ))
    TIMINGS+=("$(printf '%5dm%02ds  %s' $((s / 60)) $((s % 60)) "$STEP_NAME")")
  fi
  STEP_NAME=""
}
report() {
  step_end
  echo; echo "=== Step times"; printf '%s\n' "${TIMINGS[@]}"
  echo "Total: $(( ($(date +%s) - T0) / 60 )) min"
}
T0="$(date +%s)"

# ---- build (skipped in publish mode when the same commit was already built and checked) -------------------------------
MARK="$OUT/.checked"
if [ "$mode" = publish ] && [ -f "$MARK" ] && [ "$(cat "$MARK")" = "$commit" ]; then
  echo "Reusing the checked files in $OUT (commit $commit)."
else
  rm -rf "$OUT"; mkdir -p "$OUT"

  step "Signing preflight"
  # A Keychain permission prompt would stop the build 30 minutes in. Sign a copy of a tiny file first; wait 90 s at most.
  probe="$WORK/sign-probe"; cp /bin/echo "$probe"
  codesign --force --sign "$SIGNING_IDENTITY" "$probe" >/dev/null 2>&1 &
  pid=$!; n=0
  while kill -0 "$pid" 2>/dev/null; do
    n=$((n + 1))
    if [ "$n" -gt 90 ]; then kill "$pid" 2>/dev/null || true; die "Signing hangs: a Keychain prompt may be waiting. Click Allow (Always Allow) and run again."; fi
    sleep 1
  done
  wait "$pid" || die "codesign with identity $SIGNING_IDENTITY failed (certificate missing?)."
  rm -f "$probe"

  step "Worktrees (app and Velm)"
  prepare_worktree() { # <repo> <dir> <sha> <keep node_modules: 1|0>
    local repo="$1" dir="$2" sha="$3"
    if [ -e "$dir/.git" ]; then
      git -C "$dir" checkout --force --detach "$sha"
      git -C "$dir" reset --hard "$sha" >/dev/null
      git -C "$dir" clean -fdx -e node_modules -q
    else
      mkdir -p "$(dirname "$dir")"
      git -C "$repo" worktree prune
      git -C "$repo" worktree add --detach "$dir" "$sha" >/dev/null
    fi
  }
  git -C "$OBC/velm" cat-file -e "$velm_ref^{commit}" 2>/dev/null || git -C "$OBC/velm" fetch origin "$velm_ref"
  prepare_worktree "$REPO_ROOT" "$APP_SRC" "$commit"
  prepare_worktree "$OBC/velm" "$VELM_SRC" "$velm_ref"
  [ "$(git -C "$APP_SRC" rev-parse HEAD)" = "$commit" ] || die "App worktree is not at $commit."
  [ -z "$(git -C "$APP_SRC" status --porcelain)" ] || die "App worktree is not clean."

  step "Velm: web client and velmd"
  (
    cd "$VELM_SRC"
    rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
    wasm_version="$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/[",]/,""); print $3; exit}' Cargo.lock)"
    have="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
    if [ "$have" != "$wasm_version" ]; then
      echo "Installing wasm-bindgen-cli $wasm_version into $CARGO_HOME/bin"
      "${NICE[@]}" cargo install --locked wasm-bindgen-cli --version "$wasm_version"
    fi
    export CARGO_TARGET_DIR="$TARGET/velm"
    "${NICE[@]}" scripts/build-web.sh
    "${NICE[@]}" cargo build --release -p velmd
  )
  VELMD="$TARGET/velm/release/velmd"
  [ -x "$VELMD" ] && [ -f "$VELM_SRC/web/dist/index.html" ] || die "The Velm build is incomplete."

  step "bun install (tauri cli and app)"
  (
    cd "$APP_SRC"
    bun install --frozen-lockfile --ignore-scripts
    bun install --cwd tools/tauri-cli --frozen-lockfile --ignore-scripts
    test "$(tools/tauri-cli/node_modules/.bin/tauri --version)" = "tauri-cli $TAURI_CLI_VERSION"
  )
  export PATH="$APP_SRC/tools/tauri-cli/node_modules/.bin:$PATH"

  step "Version, voice runtime"
  (
    cd "$APP_SRC"
    test "$(bun scripts/codebot/ci-version.ts "$build_number" --write)" = "$version"
    "${NICE[@]}" bun scripts/prepare-voice.ts --runtime-only
    # The app has the hardened runtime: dlopen refuses a library that is not signed by the app's team, and the voice
    # host then answers "runtime-unavailable" (v0.80.170: the mic said "Run bun run voice:prepare"). Tauri does not sign
    # Resources, so the stage script signs the libraries with the app's identity here.
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" bun crates/tauri-shell/tools/stage-voice-runtime.ts
    bun crates/tauri-shell/tools/verify-voice-runtime.ts .codebot-build/tauri-resources/voice/runtime
    # The Computer Use driver (pinned in native-runtime.lock.json, checked by hash). The Electron build shipped it in
    # Resources/cua-driver; without it the settings say "This build ... carries no Computer Use driver".
    bun scripts/install-cua-driver.ts darwin arm64
    test -x build/cua-driver/darwin/arm64/cua-driver || die "The Computer Use driver was not installed."
  )

  step "Stage Velm, page of the shell"
  (
    cd "$APP_SRC"
    bun scripts/stage-velm-web.ts --source "$VELM_SRC/web/dist" --require
    bun scripts/stage-rust-binaries.ts --profile release --velmd "$VELMD" --tauri
    # After the stage: Vite copies src/renderer/public (the staged /velm/ pages) into the page at build time. A page
    # built before the stage ships without Velm ("Velm does not respond", v0.80.56).
    "${NICE[@]}" bun x vite build --config crates/tauri-shell/web/vite.config.ts
    test -f crates/tauri-shell/web/dist/velm/boards.html && test -f crates/tauri-shell/web/dist/velm/vellum_web_bg.wasm \
      || die "The page of the shell has no Velm pages."
  )

  step "tauri build (compile, sign, updater archive)"
  (
    cd "$APP_SRC/crates/tauri-shell"
    # Signed only: never set the Apple notarization variables.
    unset APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
    jq -n --arg key "$(tr -d '\n' < "$PUBKEY_FILE")" '{plugins: {updater: {pubkey: $key}}}' > "$WORK/updater-key.json"
    configs=(--config tauri.release.conf.json --config tauri.updater.conf.json --config "$WORK/updater-key.json" --config tauri.velm.conf.json --config tauri.cua-driver.mac.conf.json)
    if [ -d ../../resources/project-template ]; then configs+=(--config tauri.template.conf.json); fi
    # The secrets are read here and exist only in the environment of this one command.
    TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY_FILE")" \
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(cat "$PASSWORD_FILE")" \
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" \
    CARGO_TARGET_DIR="$TARGET/app" \
      "${NICE[@]}" tauri build "${configs[@]}" --features updater --target aarch64-apple-darwin --bundles app
  )
  BUNDLE="$TARGET/app/aarch64-apple-darwin/release/bundle/macos"
  APP="$BUNDLE/CodeBot.app"

  step "Package (ZIP, latest-mac.yml, tauri-latest.json, archive, sig)"
  (
    cd "$APP_SRC"
    bun scripts/package-tauri-mac.ts \
      --app "$APP" \
      --updater-archive "$BUNDLE/CodeBot.app.tar.gz" \
      --version "$version" \
      --notes "CodeBot v$version" \
      --out "$OUT"
  )

  step "DMG (drag to Applications, signed)"
  DMG="$OUT/CodeBot-$version-arm64.dmg"
  stage="$WORK/dmg-stage"; rm -rf "$stage"; mkdir -p "$stage"
  ditto "$APP" "$stage/CodeBot.app"
  ln -s /Applications "$stage/Applications"
  rm -f "$DMG"
  hdiutil create -quiet -volname "CodeBot" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$DMG"
  rm -rf "$stage"
  codesign --force --sign "$SIGNING_IDENTITY" --timestamp "$DMG" || codesign --force --sign "$SIGNING_IDENTITY" --timestamp=none "$DMG"

  step "Checks"
  fail=0
  ok() { echo "  OK    $1"; }
  bad() { echo "  FAIL  $1"; fail=1; }
  check() { local what="$1"; shift; if "$@" >/dev/null 2>&1; then ok "$what"; else bad "$what"; fi; }

  check "codesign --verify --deep --strict" codesign --verify --deep --strict --verbose=2 "$APP"
  details="$(codesign -dvv "$APP" 2>&1)"
  echo "$details" | grep -q "Identifier=app.codebot.desktop" && ok "Identifier=app.codebot.desktop" || bad "bundle identifier"
  echo "$details" | grep -q "TeamIdentifier=$TEAM_ID" && ok "TeamIdentifier=$TEAM_ID" || bad "team id"
  echo "$details" | grep -q "Authority=Developer ID Application" && ok "Authority=Developer ID Application" || bad "authority"
  # The SHA-1 of the certificate that signed the app (read from the signed app, not from the Keychain).
  certdir="$WORK/cert"; rm -rf "$certdir"; mkdir -p "$certdir"
  (cd "$certdir" && codesign -d --extract-certificates=cert "$APP" >/dev/null 2>&1) || true
  sha1="$(openssl x509 -inform der -in "$certdir/cert0" -noout -fingerprint -sha1 2>/dev/null | sed 's/.*=//; s/://g' || true)"
  [ "$sha1" = "$SIGNING_IDENTITY" ] && ok "signed with identity $SIGNING_IDENTITY" || bad "signing identity is '$sha1'"
  rm -rf "$certdir"
  check "hdiutil verify (DMG)" hdiutil verify "$DMG"
  check "DMG codesign --verify --strict" codesign --verify --strict "$DMG"
  mnt="$WORK/dmg-mnt"; mkdir -p "$mnt"
  if hdiutil attach -readonly -nobrowse -noautoopen -quiet -mountpoint "$mnt" "$DMG" >/dev/null 2>&1; then
    check "DMG app passes codesign --verify --deep --strict" codesign --verify --deep --strict "$mnt/CodeBot.app"
    [ -L "$mnt/Applications" ] && ok "DMG has the Applications link" || bad "DMG has no Applications link"
    hdiutil detach -quiet "$mnt" >/dev/null 2>&1 || hdiutil detach -force -quiet "$mnt" >/dev/null 2>&1 || true
  else
    bad "DMG does not mount"
  fi
  rmdir "$mnt" 2>/dev/null || true
  [ -x "$APP/Contents/MacOS/velmd" ] && ok "velmd present" || bad "velmd missing in Contents/MacOS"
  [ -f "$APP/Contents/Resources/icon.icns" ] && ok "icon.icns present" || bad "icon.icns missing"
  # The macOS 26 icon (Icon Composer, `CFBundleIconName`); older macOS versions use its flat images or icon.icns.
  [ -f "$APP/Contents/Resources/Assets.car" ] && ok "Assets.car present" || bad "Assets.car missing"
  iconutil -c iconset -o "$WORK/icon-check.iconset" "$APP/Contents/Resources/icon.icns" >/dev/null 2>&1 \
    && [ "$(ls "$WORK/icon-check.iconset" | wc -l | tr -d ' ')" = "10" ] && ok "icon.icns has 10 sizes (16 to 1024)" \
    || bad "icon.icns does not have the 10 sizes of the macOS icon"
  rm -rf "$WORK/icon-check.iconset"
  cua="$APP/Contents/Resources/cua-driver/darwin/arm64/cua-driver"
  [ -x "$cua" ] && ok "Computer Use driver present" || bad "Computer Use driver missing in Contents/Resources/cua-driver"
  # It must keep the Cua AI signature (its own entitlements and hardened runtime), as in the Electron build.
  # Read the details into a variable first: with pipefail, `codesign | grep -q` fails when grep stops early (SIGPIPE).
  cua_details="$(codesign -dvv "$cua" 2>&1 || true)"
  if echo "$cua_details" | grep -q "TeamIdentifier=YCK386LBJ7" && codesign --verify --strict "$cua" >/dev/null 2>&1; then
    ok "Computer Use driver keeps the Cua signature"
  else
    bad "Computer Use driver was re-signed or is unsigned"
  fi
  plist="$APP/Contents/Info.plist"
  for key in CFBundleName CFBundleDisplayName; do
    value="$(/usr/libexec/PlistBuddy -c "Print :$key" "$plist" 2>/dev/null || true)"
    [ "$value" = "CodeBot" ] && ok "$key=CodeBot" || bad "$key=$value (want CodeBot)"
  done
  icon_name="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconName' "$plist" 2>/dev/null || true)"
  [ "$icon_name" = "Icon" ] && ok "CFBundleIconName=Icon" || bad "CFBundleIconName=$icon_name (want Icon)"
  v1="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")"
  v2="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")"
  [ "$v1" = "$version" ] && ok "CFBundleShortVersionString=$v1" || bad "CFBundleShortVersionString=$v1 (want $version)"
  [ "$v2" = "$version" ] && ok "CFBundleVersion=$v2" || bad "CFBundleVersion=$v2 (want $version)"
  exe="$APP/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")"
  grep -aq "The updater is on." "$exe" && ok "updater compiled in (\"The updater is on.\")" || bad "updater not compiled in"
  # The voice libraries must carry the app's team signature, and the app's own voice host must load them: the speech
  # detector of the bundled runtime then hears no speech in one second of silence (a load failure answers true).
  voice_rt="$APP/Contents/Resources/voice/runtime"
  for lib in libsherpa-onnx-c-api.dylib libonnxruntime.dylib; do
    lib_details="$(codesign -dvv "$voice_rt/$lib" 2>&1 || true)"
    if echo "$lib_details" | grep -q "TeamIdentifier=$TEAM_ID" && codesign --verify --strict "$voice_rt/$lib" >/dev/null 2>&1; then
      ok "voice library $lib signed by $TEAM_ID"
    else
      bad "voice library $lib is not signed by $TEAM_ID (the mic and spoken replies will fail)"
    fi
  done
  silence="$(head -c 32000 /dev/zero | base64 | tr -d '\n')"
  voice_answer="$(printf '{"id":1,"library":"%s","speechDetector":"%s","pcm":"%s"}\n' \
    "$voice_rt/libsherpa-onnx-c-api.dylib" "$voice_rt/silero_vad_v5.onnx" "$silence" \
    | "$exe" --codebot-voice-host transcription 2>/dev/null || true)"
  case "$voice_answer" in
    *'"speech":false'*) ok "voice host loads the bundled voice runtime" ;;
    *) bad "voice host cannot load the bundled voice runtime (answer: ${voice_answer:-none})" ;;
  esac
  if bun "$APP_SRC/scripts/release/verify-mac-update.ts" --dir "$OUT" --version "$version" --pubkey "$(tr -d '\n' < "$PUBKEY_FILE")" --repository "$REPOSITORY"; then
    ok "update files (see lines above)"
  else
    bad "update files"
  fi
  [ "$fail" = 0 ] || { report; die "Checks failed. Nothing was uploaded."; }
  echo "$commit" > "$MARK"
  { echo "version $version"; echo "commit $commit"; echo "velm $velm_ref"; report; } > "$OUT/BUILD-REPORT.txt"
fi

ls -la "$OUT"
if [ "$mode" = dry ]; then
  report
  echo "Dry run done. Files: $OUT (nothing uploaded)."
  exit 0
fi

# ---- publish ----------------------------------------------------------------------------------------------------
step "Upload the Mac files"
shopt -s nullglob
[ -f "$OUT/tauri-latest.json" ] || die "No tauri-latest.json in $OUT."
files=("$OUT"/*.zip "$OUT"/latest-mac.yml "$OUT"/*.app.tar.gz "$OUT"/*.app.tar.gz.sig)
[ "${#files[@]}" -eq 4 ] || die "Expected 4 Mac files (without the DMG and tauri-latest.json) in $OUT, found ${#files[@]}."
dmgs=("$OUT"/*.dmg)
if [ "${#dmgs[@]}" -eq 1 ] && [ -f "${dmgs[0]}" ]; then files+=("${dmgs[0]}")
else echo "WARNING: no DMG in $OUT (built before the DMG step existed); uploading without it." >&2; fi
gh release upload "$tag" "${files[@]}" --repo "$REPOSITORY" --clobber
# Merge the darwin-aarch64 entry into the release's tauri-latest.json; never replace the windows-x86_64 entry.
FEED=(bun "$REPO_ROOT/scripts/release/tauri-feed.ts")
"${FEED[@]}" publish --tag "$tag" --file "$OUT/tauri-latest.json" --repository "$REPOSITORY" \
  || die "Could not merge the Mac entry into tauri-latest.json of $tag."
# The files are uploaded: free the lock, so other builds need not wait for the Windows files.
lock_release

step "Wait for the Windows files"
deadline=$(( $(date +%s) + WAIT_LIMIT_MIN * 60 ))
while :; do
  names="$(gh release view "$tag" --repo "$REPOSITORY" --json assets --jq '.assets[].name')"
  have_win=0
  echo "$names" | grep -q '\.exe$' && echo "$names" | grep -qx 'latest.yml' \
    && "${FEED[@]}" check --tag "$tag" --require windows-x86_64 --repository "$REPOSITORY" >/dev/null && have_win=1
  [ "$have_win" = 1 ] && break
  [ "$(date +%s)" -lt "$deadline" ] || die "Windows files still missing after $WAIT_LIMIT_MIN min. The draft stays unpublished; run --publish again."
  echo "  waiting for the Windows files $(date +%H:%M:%S)"; sleep 60
done

step "Publish the release"
# Merge once more (a late Windows upload can race the first merge), then require both entries.
"${FEED[@]}" publish --tag "$tag" --file "$OUT/tauri-latest.json" --repository "$REPOSITORY" \
  || die "Could not merge the Mac entry into tauri-latest.json of $tag."
"${FEED[@]}" check --tag "$tag" --require darwin-aarch64,windows-x86_64 --repository "$REPOSITORY" \
  || die "tauri-latest.json of $tag lacks an entry. The draft stays unpublished."
gh release edit "$tag" --repo "$REPOSITORY" --draft=false --latest
report
echo "Published $tag."
