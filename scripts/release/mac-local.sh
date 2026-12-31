#!/bin/bash
# Builds the macOS release of CodeBot (the Rust/Tauri app) on this Mac instead of GitHub. It does what the
# CI jobs `build-velm-macos` and `build-macos-tauri` of .github/workflows/release.yml do, then packages with
# scripts/package-tauri-mac.ts (the same script as CI).
#
#   scripts/release/mac-local.sh --publish --notes <file> [--push] [--commit <sha>]
#       The whole release in one command: pick the next version, build, sign, check, make the GitHub release with the
#       Mac files, set it as Latest and wait until the update feed answers with it. The commit (default: HEAD) must be
#       on main of the remote `codebot`; --push puts it there (fast-forward only) after the checks pass.
#       Windows and Linux get no new files: latest.yml and latest-linux.yml of the last release that had them are
#       carried forward (scripts/release/tauri-feed.ts), so those apps see no update instead of an error.
#   scripts/release/mac-local.sh --dry-run [--version 0.80.9999] [--commit <sha>]
#       Build and check only. Files go to $OBC/build/out/<version>/. Nothing is uploaded. A --publish of the same
#       commit, version and settings then uses these files.
#   scripts/release/mac-local.sh --publish v0.80.123 [--commit <sha>]
#       Add the Mac files to a draft release that GitHub made (release.yml started by hand, with the repository variable
#       CODEBOT_MAC_BUILD=local), then publish it. tauri-latest.json is merged, not replaced, so the Windows job can add
#       its entry before or after.
#   --notes <file>    The news of this version, in Markdown. The app shows them in "What's new", and they are the text of
#       the release page. A new release needs them: without them it stops at once and shows an example. --no-notes
#       releases without news. Give a --dry-run the same file, or --publish builds again.
#   --rollback        Permit a release that lacks the commit of the newest release. Without it the script stops, because
#       such a release takes fixes away from all users.
#   --full-optimize   Use the slower compiler settings of Cargo.toml (smaller app, slower build). See "Compiler settings".
#   scripts/release/mac-local.sh --clean [--all]
#       Delete the worktrees, the cargo target dirs and the temp files in $OBC/build. --all also deletes build/out.
#
# One run at a time: every mode takes the lock $OBC/tmp/locks/mac-local.lock (pid, mode, version, commit, start).
# A second run waits for it and prints the holder. MAC_LOCAL_NO_WAIT=1 stops with exit code 75 instead. A lock of a
# dead process is removed automatically. MAC_LOCAL_LOCK_TEST=<seconds> only takes the lock, sleeps and exits (test).
#
# The DMG (CodeBot-<version>-arm64.dmg) is made from the signed app with hdiutil and signed with the same identity.
# Everything lives in $OBC (default ~/OBC-Dev/release). To remove it all: scripts/release/mac-local.sh --clean --all
# Signing: Developer ID Application, by SHA-1 identity (two certificates share the name). Signed only, not notarized
# (same as CI today). The updater key is read from ~/.tauri here and goes only to the environment of `tauri build`.
# This script never turns on `set -x` and never prints the key or its password.
set -euo pipefail
set +x

OBC="${OBC:-$HOME/OBC-Dev/release}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REPOSITORY="ibrahimbisen/CodeBot"
REMOTE="codebot"
VELM_DEFAULT_REF="15c338c24168d97aba82ec7fa0e8ef074d8681f6"
SIGNING_IDENTITY="${CODEBOT_SIGNING_IDENTITY:-E8F7BB41EE6B60F8B9812E30831D9770344D7EFD}"
TEAM_ID="PBF542K4U3"
TAURI_CLI_VERSION="2.13.0"
KEY_FILE="$HOME/.tauri/openbot-code-updater.key"
PUBKEY_FILE="$KEY_FILE.pub"
JOBS="${CODEBOT_BUILD_JOBS:-8}"            # 12 cores: leave 4 free

BUILD="$OBC/build"
APP_SRC="$BUILD/src/app"
VELM_SRC="$BUILD/src/velm"
VELM_CACHE="$BUILD/velm-cache"
VELM_URL="https://github.com/ibrahimbisen/Velm.git"
TARGET="$BUILD/target"
WORK="$BUILD/tmp"

mode=""; version=""; commit=""; tag=""; clean_all=0; push=0; new_release=0; full_optimize=0; rollback=0; notes=""; no_notes=0
usage() { sed -n '2,36p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) mode=dry ;;
    --publish) mode=publish; case "${2:-}" in v*) tag="$2"; shift ;; esac ;;
    --push) push=1 ;;
    --full-optimize) full_optimize=1 ;;
    --rollback) rollback=1 ;;
    --clean) mode=clean ;;
    --all) clean_all=1 ;;
    --version) version="${2:-}"; shift ;;
    --commit) commit="${2:-}"; shift ;;
    --notes) notes="${2:-}"; [ -n "$notes" ] || usage; shift ;;
    --no-notes) no_notes=1 ;;
    -h|--help) usage ;;
    *) echo "Unknown option: $1" >&2; usage ;;
  esac
  shift
done
[ -n "$mode" ] || [ -n "${MAC_LOCAL_LOCK_TEST:-}" ] || usage

die() { echo "mac-local: $*" >&2; exit 1; }

WHATS_NEW="$REPO_ROOT/scripts/release/whats-new.ts"
WHATS_NEW_FILE="src/renderer/src/features/updates/whats-new-releases.json"
NOTES_ARGS=(); NOTES_KEY=""
if [ -n "$notes" ]; then
  [ -r "$notes" ] || die "Cannot read the notes file $notes."
  notes="$(cd "$(dirname "$notes")" && pwd)/$(basename "$notes")"
  PATH="$HOME/.bun/bin:$PATH" bun "$WHATS_NEW" check --notes "$notes" || die "Correct $notes and run again."
  NOTES_ARGS=(--notes "$notes")
  NOTES_KEY=" notes $(shasum -a 256 "$notes" | cut -c1-16)"
elif [ "$mode" = publish ] && [ -z "$tag" ] && [ "$no_notes" = 0 ]; then
  cat >&2 <<'NOTES'
mac-local: This release has no news. Write them to a file and add --notes <file>. The app shows them in "What's new"
after the update, and they are the text of the release page. Write short, plain sentences; the first sentence of an
item is its title. Leave out the parts that you do not need:

New:
- Checker keeps an agent at work. Open the side panel of an agent chat and choose Open Checker.

Improved:
- The usage pop-up has two columns.

Fixed:
- Copy and paste work each time.

After the update:
- Update CodeBot on your other computers too.

To release without news: --no-notes.
NOTES
  exit 1
elif [ "$mode" = dry ]; then
  echo "This dry run has no --notes. A --publish with --notes builds again."
fi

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
  rm -rf "$BUILD/src" "$TARGET" "$WORK" "$VELM_CACHE"
  if [ "$clean_all" = 1 ]; then rm -rf "$BUILD/out"; fi
  rmdir "$BUILD" 2>/dev/null || true
  echo "Cleaned $BUILD (all=$clean_all)."
  exit 0
fi

# ---- input checks ---------------------------------------------------------------------------------------------
case "$OBC" in "$HOME"/*) ;; *) die "OBC must be under \$HOME." ;; esac
command -v gh >/dev/null || die "gh is not installed."
# The next version: major.minor of package.json and one more than the highest build number of that major.minor in any
# release, draft or tag. A new major.minor starts at build 1.
next_version() { # <commit>
  local base highest releases tags
  base="$(git -C "$REPO_ROOT" show "$1:package.json" | jq -r .version | cut -d. -f1,2)"
  releases="$(gh api --paginate "repos/$REPOSITORY/releases?per_page=100" --jq '.[].tag_name')" || return 1
  tags="$(git -C "$REPO_ROOT" ls-remote --tags "$REMOTE" | sed 's|.*refs/tags/||')" || return 1
  highest="$(printf '%s\n' "$releases" "$tags" \
    | sed -nE "s/^v${base//./\\.}\.([0-9]+)\$/\1/p" | sort -n | tail -n 1)"
  echo "$base.$((${highest:-0} + 1))"
}
require_newest_release() { # <commit>
  local newest released
  newest="$(gh release view --repo "$REPOSITORY" --json tagName --jq .tagName)" || die "Cannot read the newest release."
  git -C "$REPO_ROOT" fetch -q --no-tags "$REMOTE" "refs/tags/$newest" || die "Cannot fetch the tag $newest of the newest release."
  released="$(git -C "$REPO_ROOT" rev-parse 'FETCH_HEAD^{commit}')"
  if git -C "$REPO_ROOT" merge-base --is-ancestor "$released" "$1"; then return 0; fi
  if [ "$rollback" = 1 ]; then
    echo "WARNING: rollback: commit $1 lacks changes of the newest release $newest." >&2
    return 0
  fi
  die "Commit $1 lacks the newest release $newest ($released): users would lose its changes. Merge main first, or add --rollback."
}
warn_without_full_test() { # <commit>
  local runs
  if ! runs="$(gh api "repos/$REPOSITORY/actions/runs?event=push&status=success&per_page=100" \
    --jq '.workflow_runs[]|select(.name=="Rust tests")|.head_commit.message' 2>/dev/null)"; then
    echo "WARNING: the test runs on GitHub could not be read. The release goes on." >&2
  elif ! grep -qxF "Full test of $1" <<<"$runs"; then
    echo "WARNING: no successful full test run of commit $1 was found on GitHub. The release goes on." >&2
  fi
}
if [ "$mode" = publish ] && [ -z "$tag" ]; then
  new_release=1
  [ -z "$version" ] || die "--publish picks the version itself. Leave out --version."
  commit="$(git -C "$REPO_ROOT" rev-parse "${commit:-HEAD}^{commit}")" || die "Unknown commit."
  git -C "$REPO_ROOT" fetch -q "$REMOTE" main || die "Cannot fetch main of $REMOTE."
  remote_main="$(git -C "$REPO_ROOT" rev-parse FETCH_HEAD)"
  if git -C "$REPO_ROOT" merge-base --is-ancestor "$commit" "$remote_main"; then push=0
  elif [ "$push" = 0 ]; then die "Commit $commit is not on main of $REMOTE. Add --push to put it there."
  elif ! git -C "$REPO_ROOT" merge-base --is-ancestor "$remote_main" "$commit"; then
    die "main of $REMOTE has commits that $commit lacks. Merge them first."
  fi
  # A GitHub build of the same push would publish a second release.
  if git -C "$REPO_ROOT" show "$commit:.github/workflows/release.yml" | sed -n '/^on:/,/^permissions:/p' | grep -q '^  push:'; then
    die "release.yml of $commit still starts a GitHub release on each push to main."
  fi
  # A GitHub release run that ends later would make its older version Latest again.
  running="$(gh run list --repo "$REPOSITORY" --workflow release.yml --limit 20 --json status --jq '[.[]|select(.status!="completed")]|length')" \
    || die "Cannot read the GitHub runs."
  [ "$running" = 0 ] || die "A GitHub Release run is not finished. Wait for it or cancel it, then run again."
elif [ "$mode" = publish ]; then
  case "$tag" in v[0-9]*.[0-9]*.[0-9]*) ;; *) die "--publish needs a tag like v0.80.123." ;; esac
  [ -z "$version" ] || [ "$version" = "${tag#v}" ] || die "--version and --publish tag disagree."
  version="${tag#v}"
  is_draft="$(gh release view "$tag" --repo "$REPOSITORY" --json isDraft --jq .isDraft)" || die "No release $tag."
  [ "$is_draft" = true ] || die "Release $tag is not a draft."
  if [ -z "$commit" ]; then commit="$(gh release view "$tag" --repo "$REPOSITORY" --json targetCommitish --jq .targetCommitish)"; fi
fi
if [ -z "$version" ]; then
  version="$(next_version "${commit:-HEAD}")" || die "Cannot find the next version."
fi
[ "$new_release" = 0 ] || tag="v$version"
echo "Version $version"
printf '%s' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[1-9][0-9]{0,8}$' || die "Version $version is not major.minor.build."
build_number="${version##*.}"
[ -n "$commit" ] || commit="$(git -C "$REPO_ROOT" rev-parse HEAD)"
if ! git -C "$REPO_ROOT" cat-file -e "$commit^{commit}" 2>/dev/null; then
  git -C "$REPO_ROOT" fetch "$REMOTE" "$commit" || die "Commit $commit is not here and not on $REMOTE."
fi
commit="$(git -C "$REPO_ROOT" rev-parse "$commit^{commit}")"
if [ "$mode" = publish ]; then
  require_newest_release "$commit"
  warn_without_full_test "$commit"
fi
velm_ref="${VELM_REF:-$VELM_DEFAULT_REF}"
printf '%s' "$velm_ref" | grep -Eq '^[0-9a-f]{40}$' || die "VELM_REF must be a full 40-character commit SHA."

mkdir -p "$OBC"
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
if [ -f "$OBC/tools/env.sh" ]; then . "$OBC/tools/env.sh"; fi
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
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
  rm -rf "$TARGET/app-fast" "$TARGET/app-full" "$TARGET/velm"
  printf '%s\n' "$TOOLCHAIN" > "$TARGET/.toolchain"
fi
NICE=(nice -n 10)
# ---- Compiler settings ------------------------------------------------------------------------------------------
# Fast (default): our own crates compile in parts (incremental, no link-time optimization), so a release after a small
# fix recompiles only what changed. Other people's crates rarely change and keep codegen-units 1. Measured on an Apple
# M6 (12 cores, 8 jobs): this step takes 14 to 18 s after a small change (2 min after a change in 25 crates) instead of
# 6 min; the program is 160 MB instead of 139 MB and the update download 126 MB instead of 122 MB. How much slower the
# program runs is not measured. --full-optimize uses Cargo.toml as it is (thin LTO, 1 codegen unit), in its own target dir.
CARGO_ARGS=(); PROFILE_ENV=()
if [ "$full_optimize" = 1 ]; then
  SETTINGS=full; APP_TARGET="$TARGET/app-full"
else
  SETTINGS=fast; APP_TARGET="$TARGET/app-fast"
  PROFILE_ENV=(CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256 CARGO_PROFILE_RELEASE_INCREMENTAL=true)
  CARGO_ARGS=(-- --config 'profile.release.package."*".codegen-units=1')
fi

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
BUILD_KEY="$commit $velm_ref $SETTINGS$NOTES_KEY"
if [ "$mode" = publish ] && [ -f "$MARK" ] && [ "$(cat "$MARK")" = "$BUILD_KEY" ]; then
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
  # Velm is built only when its commit or the toolchain changes; the finished files stay in $VELM_CACHE.
  velm_dir="$VELM_CACHE/$velm_ref"
  velm_key="$RUSTUP_TOOLCHAIN $TOOLCHAIN"
  velm_cached=0
  [ "$(cat "$velm_dir/.complete" 2>/dev/null || true)" = "$velm_key" ] && velm_cached=1
  if [ "$velm_cached" = 0 ]; then
    [ -e "$OBC/velm/.git" ] || git clone -q "$VELM_URL" "$OBC/velm"
    git -C "$OBC/velm" cat-file -e "$velm_ref^{commit}" 2>/dev/null || git -C "$OBC/velm" fetch origin "$velm_ref"
    prepare_worktree "$OBC/velm" "$VELM_SRC" "$velm_ref"
  fi
  prepare_worktree "$REPO_ROOT" "$APP_SRC" "$commit"
  [ "$(git -C "$APP_SRC" rev-parse HEAD)" = "$commit" ] || die "App worktree is not at $commit."
  [ -z "$(git -C "$APP_SRC" status --porcelain)" ] || die "App worktree is not clean."

  step "Velm: web client and velmd"
  if [ "$velm_cached" = 1 ]; then echo "Velm $velm_ref is built already."; else (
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
    "${NICE[@]}" cargo build --release --locked -p velmd
    rm -rf "$velm_dir"; mkdir -p "$velm_dir/web"
    cp -R web/dist "$velm_dir/web/dist"
    cp "$TARGET/velm/release/velmd" "$velm_dir/velmd"
    printf '%s\n' "$velm_key" > "$velm_dir/.complete"
  ); fi
  VELMD="$velm_dir/velmd"
  [ -x "$VELMD" ] && [ -f "$velm_dir/web/dist/index.html" ] || die "The Velm build is incomplete."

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
    bun "$WHATS_NEW" write --version "$version" --file "$WHATS_NEW_FILE" ${NOTES_ARGS[@]+"${NOTES_ARGS[@]}"}
    "${NICE[@]}" bun scripts/prepare-voice.ts --runtime-only
    # The app has the hardened runtime: dlopen refuses a library that is not signed by the app's team, and the voice
    # host then answers "runtime-unavailable" (v0.80.170: the mic said "Run bun run voice:prepare"). Tauri does not sign
    # Resources, so the stage script signs the libraries with the app's identity here.
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" bun crates/tauri-shell/tools/stage-voice-runtime.ts
    bun crates/tauri-shell/tools/verify-voice-runtime.ts .codebot-build/tauri-resources/voice/runtime
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" crates/tauri-shell/lid-helper/build.sh
    login_window=.codebot-build/tauri-resources/login-window
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" CODEBOT_APP_VERSION="$version" \
      CODEBOT_UPDATER_PUBKEY="$(tr -d '\n' < "$PUBKEY_FILE")" CARGO_TARGET_DIR="$TARGET/login-window" \
      "${NICE[@]}" crates/login-window-helper/build.sh
    cp "$login_window/CodeBotLoginWindow.app/Contents/MacOS/codebot-login-window" "$WORK/codebot-login-window"
    TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY_FILE")" \
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(cat "$PASSWORD_FILE")" \
      tauri signer sign "$WORK/codebot-login-window" >/dev/null
    mv "$WORK/codebot-login-window.sig" "$login_window/login-window.sig"
    rm "$WORK/codebot-login-window"
    # The Computer Use driver (pinned in native-runtime.lock.json, checked by hash). The Electron build shipped it in
    # Resources/cua-driver; without it the settings say "This build ... carries no Computer Use driver".
    bun scripts/install-cua-driver.ts darwin arm64
    test -x build/cua-driver/darwin/arm64/cua-driver || die "The Computer Use driver was not installed."
  )

  step "Stage Velm, page of the shell"
  (
    cd "$APP_SRC"
    bun scripts/stage-velm-web.ts --source "$velm_dir/web/dist" --require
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
    # The version is in this config on purpose: cargo does not watch package.json, so with a warm cache the app would
    # keep the version of the last build inside and offer its own update for ever. A changed config rebuilds the shell.
    jq -n --arg key "$(tr -d '\n' < "$PUBKEY_FILE")" --arg version "$version" '{version: $version, plugins: {updater: {pubkey: $key}}}' > "$WORK/updater-key.json"
    configs=(--config tauri.release.conf.json --config tauri.updater.conf.json --config "$WORK/updater-key.json" --config tauri.velm.conf.json --config tauri.cua-driver.mac.conf.json --config tauri.lid-helper.mac.conf.json --config tauri.login-window.mac.conf.json --config tauri.background.mac.conf.json)
    if [ -d ../../resources/project-template ]; then configs+=(--config tauri.template.conf.json); fi
    # The secrets are read here and exist only in the environment of this one command.
    TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY_FILE")" \
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(cat "$PASSWORD_FILE")" \
    APPLE_SIGNING_IDENTITY="$SIGNING_IDENTITY" \
    CARGO_TARGET_DIR="$APP_TARGET" \
      "${NICE[@]}" env ${PROFILE_ENV[@]+"${PROFILE_ENV[@]}"} tauri build "${configs[@]}" --features updater \
      --target aarch64-apple-darwin --bundles app ${CARGO_ARGS[@]+"${CARGO_ARGS[@]}"}
  )
  BUNDLE="$APP_TARGET/aarch64-apple-darwin/release/bundle/macos"
  APP="$BUNDLE/CodeBot.app"

  step "Package (ZIP, feeds, DMG)"
  DMG="$OUT/CodeBot-$version-arm64.dmg"
  make_dmg() { # The DMG: drag to Applications, signed.
    local stage="$WORK/dmg-stage"
    rm -rf "$stage" && mkdir -p "$stage" && ditto "$APP" "$stage/CodeBot.app" && ln -s /Applications "$stage/Applications" \
      && hdiutil create -quiet -volname "CodeBot" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$DMG" \
      && rm -rf "$stage" \
      && { codesign --force --sign "$SIGNING_IDENTITY" --timestamp "$DMG" || codesign --force --sign "$SIGNING_IDENTITY" --timestamp=none "$DMG"; }
  }
  make_dmg &
  dmg_pid=$!
  package_ok=1
  (
    cd "$APP_SRC"
    bun scripts/package-tauri-mac.ts \
      --app "$APP" \
      --updater-archive "$BUNDLE/CodeBot.app.tar.gz" \
      --version "$version" \
      --notes "CodeBot v$version" \
      --out "$OUT"
  ) || package_ok=0
  wait "$dmg_pid" || die "The DMG was not made."
  [ "$package_ok" = 1 ] || die "The update files were not made."

  step "Checks"
  fail=0
  ok() { echo "  OK    $1"; }
  bad() { echo "  FAIL  $1"; fail=1; }
  check() { local what="$1"; shift; if "$@" >/dev/null 2>&1; then ok "$what"; else bad "$what"; fi; }

  check "codesign --verify --deep --strict" codesign --verify --deep --strict --verbose=2 "$APP"
  details="$(codesign -dvv "$APP" 2>&1)"
  grep -q "Identifier=app.codebot.desktop" <<<"$details" && ok "Identifier=app.codebot.desktop" || bad "bundle identifier"
  grep -q "TeamIdentifier=$TEAM_ID" <<<"$details" && ok "TeamIdentifier=$TEAM_ID" || bad "team id"
  grep -q "Authority=Developer ID Application" <<<"$details" && ok "Authority=Developer ID Application" || bad "authority"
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
  for part in plugin-catalog/catalog.json agent-import/hermes-agent/SKILL.md agent-import/grok-bot/SKILL.md provider-runtime-blocklist.json cli/codebot-cli.mjs; do
    [ -f "$APP/Contents/Resources/$part" ] && ok "$part present" || bad "$part missing in Contents/Resources"
  done
  cua="$APP/Contents/Resources/cua-driver/darwin/arm64/cua-driver"
  [ -x "$cua" ] && ok "Computer Use driver present" || bad "Computer Use driver missing in Contents/Resources/cua-driver"
  # It must keep the Cua AI signature (its own entitlements and hardened runtime), as in the Electron build.
  # Read the details into a variable first: with pipefail, `codesign | grep -q` fails when grep stops early (SIGPIPE).
  cua_details="$(codesign -dvv "$cua" 2>&1 || true)"
  if grep -q "TeamIdentifier=YCK386LBJ7" <<<"$cua_details" && codesign --verify --strict "$cua" >/dev/null 2>&1; then
    ok "Computer Use driver keeps the Cua signature"
  else
    bad "Computer Use driver was re-signed or is unsigned"
  fi
  plist="$APP/Contents/Info.plist"
  lid="$APP/Contents/Library/LaunchServices/app.codebot.desktop.lid"
  lid_owner="$(/usr/libexec/PlistBuddy -c 'Print :SMPrivilegedExecutables:app.codebot.desktop.lid' "$plist" 2>/dev/null || echo missing)"
  check "lid helper is signed as the app expects" codesign --verify --strict -R="$lid_owner" "$lid"
  launchctl plist __TEXT,__info_plist "$lid" > "$WORK/lid-info.txt" 2>/dev/null || true
  lid_client="$(sed -n 's/^.*"\(identifier .*\)";$/\1/p' "$WORK/lid-info.txt" | sed 's/\\"/"/g')"
  check "app is signed as the lid helper expects" codesign --verify --strict -R="${lid_client:-missing}" "$APP"
  login="$APP/Contents/Library/LaunchServices/CodeBotLoginWindow.app"
  check "login window helper has the Developer ID signature" codesign --verify --strict --deep \
    -R="identifier \"app.codebot.desktop.loginwindow\" and anchor apple generic and certificate leaf[subject.OU] = \"$TEAM_ID\"" "$login"
  check "login window helper is the signed build" cmp "$login/Contents/MacOS/codebot-login-window" \
    "$APP_SRC/.codebot-build/tauri-resources/login-window/CodeBotLoginWindow.app/Contents/MacOS/codebot-login-window"
  [ -s "$APP/Contents/Resources/login-window.sig" ] && ok "login-window.sig present" || bad "login-window.sig missing"
  engine="$APP/Contents/Library/LaunchAgents/app.codebot.desktop.engine.plist"
  check "background service entry is a valid plist" plutil -lint "$engine"
  engine_label="$(/usr/libexec/PlistBuddy -c 'Print :Label' "$engine" 2>/dev/null || true)"
  [ "$engine_label" = "app.codebot.desktop.engine" ] && ok "background service label" || bad "background service label is '$engine_label'"
  engine_program="$(/usr/libexec/PlistBuddy -c 'Print :BundleProgram' "$engine" 2>/dev/null || true)"
  [ -n "$engine_program" ] && [ -f "$APP/$engine_program" ] && [ -x "$APP/$engine_program" ] \
    && ok "background service program $engine_program" || bad "background service program is '$engine_program'"
  for key in CFBundleName CFBundleDisplayName; do
    value="$(/usr/libexec/PlistBuddy -c "Print :$key" "$plist" 2>/dev/null || true)"
    [ "$value" = "CodeBot" ] && ok "$key=CodeBot" || bad "$key=$value (want CodeBot)"
  done
  icon_name="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconName' "$plist" 2>/dev/null || true)"
  [ "$icon_name" = "Icon" ] && ok "CFBundleIconName=Icon" || bad "CFBundleIconName=$icon_name (want Icon)"
  contacts_text="$(/usr/libexec/PlistBuddy -c 'Print :NSContactsUsageDescription' "$plist" 2>/dev/null || true)"
  [ -n "$contacts_text" ] && ok "NSContactsUsageDescription is set" || bad "NSContactsUsageDescription is missing"
  entitlements_text="$(codesign -d --entitlements - --xml "$APP" 2>/dev/null || true)"
  grep -q "com.apple.security.personal-information.addressbook" <<<"$entitlements_text" \
    && ok "entitlement personal-information.addressbook is signed in" || bad "entitlement personal-information.addressbook is missing"
  v1="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")"
  v2="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")"
  [ "$v1" = "$version" ] && ok "CFBundleShortVersionString=$v1" || bad "CFBundleShortVersionString=$v1 (want $version)"
  [ "$v2" = "$version" ] && ok "CFBundleVersion=$v2" || bad "CFBundleVersion=$v2 (want $version)"
  exe="$APP/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")"
  # The program gets its version at compile time. The compiler can turn a short version text into number instructions, so
  # a search in the program proves nothing; cargo's record of the last build of the shell names the config it used.
  grep -qsF "\\\"version\\\":\\\"$version\\\"" "$APP_TARGET"/aarch64-apple-darwin/release/.fingerprint/codebot-tauri-shell-*/run-build-script-*.json \
    && ok "the program was compiled as version $version" || bad "the program was compiled as another version (stale build cache)"
  grep -aq "The updater is on." "$exe" && ok "updater compiled in (\"The updater is on.\")" || bad "updater not compiled in"
  test_mode="$(bash "$APP_SRC/scripts/release/check-no-test-mode.sh" "$exe" 2>&1)" && ok "no part of the test mode in the program" || bad "$test_mode"
  # The voice libraries must carry the app's team signature, and the app's own voice host must load them: the speech
  # detector of the bundled runtime then hears no speech in one second of silence (a load failure answers true).
  voice_rt="$APP/Contents/Resources/voice/runtime"
  for lib in libsherpa-onnx-c-api.dylib libonnxruntime.dylib; do
    lib_details="$(codesign -dvv "$voice_rt/$lib" 2>&1 || true)"
    if grep -q "TeamIdentifier=$TEAM_ID" <<<"$lib_details" && codesign --verify --strict "$voice_rt/$lib" >/dev/null 2>&1; then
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
  echo "$BUILD_KEY" > "$MARK"
  { echo "version $version"; echo "commit $commit"; echo "velm $velm_ref"; echo "compiler settings $SETTINGS"; report; } > "$OUT/BUILD-REPORT.txt"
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

if [ "$new_release" = 1 ]; then
  FEED=(bun "$APP_SRC/scripts/release/tauri-feed.ts")
  carried="$WORK/carried"; rm -rf "$carried"
  "${FEED[@]}" carry-manifests --out "$carried" --repository "$REPOSITORY" || die "Cannot carry the Windows and Linux files forward."
  if [ "$push" = 1 ]; then git -C "$REPO_ROOT" push "$REMOTE" "$commit:refs/heads/main" || die "The push to main failed. Nothing is published."; fi
  release_text=(--generate-notes)
  [ -z "$notes" ] || release_text=(--notes-file "$notes")
  gh release create "$tag" "${files[@]}" "$OUT/tauri-latest.json" "$carried"/*.yml --repo "$REPOSITORY" --draft \
    --target "$commit" --title "CodeBot $tag" "${release_text[@]}"
  "${FEED[@]}" check --tag "$tag" --require darwin-aarch64 --repository "$REPOSITORY" || die "The draft $tag has no correct feed. It stays a draft."
  step "Publish the release"
  gh release edit "$tag" --repo "$REPOSITORY" --draft=false --latest
  # What the installed apps read: the feed of the latest release.
  live=""
  for _ in $(seq 30); do
    live="$(curl -fsSL "https://github.com/$REPOSITORY/releases/latest/download/tauri-latest.json" 2>/dev/null | jq -r .version 2>/dev/null || true)"
    [ "$live" = "$version" ] && break
    sleep 2
  done
  # Keep the files of the last 3 versions.
  find "$BUILD/out" -mindepth 1 -maxdepth 1 -type d -print0 | xargs -0 ls -dt | tail -n +4 | while IFS= read -r old; do rm -rf "$old"; done
  report
  [ "$live" = "$version" ] || die "$tag is published, but the update feed still answers '$live'. Check it in a few minutes."
  echo "Published $tag. Press Update in the app (Settings > Updates > Check for updates; the app looks by itself each hour)."
  exit 0
fi
gh release upload "$tag" "${files[@]}" --repo "$REPOSITORY" --clobber
# Merge the darwin-aarch64 entry into the release's tauri-latest.json; never replace the windows-x86_64 entry.
FEED=(bun "$REPO_ROOT/scripts/release/tauri-feed.ts")
# Remember whether the Windows entry is already there: it must still be there after the merge.
had_windows=0
"${FEED[@]}" check --tag "$tag" --require windows-x86_64 --repository "$REPOSITORY" >/dev/null 2>&1 && had_windows=1
"${FEED[@]}" publish --tag "$tag" --file "$OUT/tauri-latest.json" --repository "$REPOSITORY" \
  || die "Could not merge the Mac entry into tauri-latest.json of $tag."
# Check again after the upload: the Mac entry and the Windows entry (when it was there) must both be in the feed.
required=darwin-aarch64
[ "$had_windows" = 1 ] && required=darwin-aarch64,windows-x86_64
"${FEED[@]}" check --tag "$tag" --require "$required" --repository "$REPOSITORY" \
  || die "tauri-latest.json of $tag lost an entry after the upload (needed: $required)."
# The files are uploaded: free the lock.
lock_release

step "Publish the release"
# The Mac entry must be in the feed; the Windows entry comes later from CI (the Windows app sees no update until then).
"${FEED[@]}" check --tag "$tag" --require darwin-aarch64 --repository "$REPOSITORY" \
  || die "tauri-latest.json of $tag lacks the Mac entry. The draft stays unpublished."
release_text=()
[ -z "$notes" ] || release_text=(--notes-file "$notes")
gh release edit "$tag" --repo "$REPOSITORY" --draft=false --latest ${release_text[@]+"${release_text[@]}"}
report
echo "Published $tag."
