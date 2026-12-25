// Type check of the Rust code for Linux on a computer without a Linux C toolchain, for example a Mac. `cargo check` links
// nothing, so stand-ins for the C compiler, `ar` and `pkg-config` are enough: they only make empty files. The check shows
// that the Rust code for Linux fits together, not that the app runs there.
//
//   rustup target add x86_64-unknown-linux-gnu
//   bun scripts/check-rust-linux.ts [arguments of cargo check]
//
// Without arguments it checks the whole app. `CARGO_TARGET_DIR` changes the build folder (about 2 GB).
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const TARGET = "x86_64-unknown-linux-gnu";
const repo = resolve(import.meta.dirname, "..");
const folder = join(repo, ".codebot-build", "rust-linux");

const COMPILER = `#!/bin/bash
out=""
previous=""
preprocess=""
for argument in "$@"; do
  [ "$previous" = "-o" ] && out="$argument"
  case "$argument" in
    -E) preprocess=1 ;;
    --version | -v) exec cc --version ;;
    -dumpmachine) echo ${TARGET}; exit 0 ;;
  esac
  previous="$argument"
done
if [ -n "$preprocess" ]; then
  kept=()
  for argument in "$@"; do
    case "$argument" in --target=*) ;; *) kept+=("$argument") ;; esac
  done
  exec cc "\${kept[@]}"
fi
[ -z "$out" ] || { mkdir -p "$(dirname "$out")" && : > "$out"; }
`;

const ARCHIVER = `#!/bin/bash
for argument in "$@"; do
  case "$argument" in *.a) printf '!<arch>\\n' > "$argument"; exit 0 ;; esac
done
`;

const PKG_CONFIG = `#!/bin/bash
case " $* " in
  *" --version "*) echo 0.29.2 ;;
  *" --modversion "*)
    case "$*" in
      *webkit2gtk* | *javascriptcoregtk*) echo 2.48.0 ;;
      *gtk+-3* | *gdk-3* | *gdk-x11* | *gdk-wayland*) echo 3.24.49 ;;
      *glib* | *gobject* | *gio* | *gmodule*) echo 2.84.0 ;;
      *) echo 99.0.0 ;;
    esac ;;
esac
`;

function standIn(name: string, text: string): string {
  const path = join(folder, name);
  writeFileSync(path, text, { mode: 0o755 });
  return path;
}

mkdirSync(folder, { recursive: true });
const compiler = standIn("cc", COMPILER);
const archiver = standIn("ar", ARCHIVER);
const variable = TARGET.replaceAll("-", "_");
const wanted = process.argv.slice(2);
const check = spawnSync(
  "cargo",
  ["check", "--target", TARGET, ...(wanted.length > 0 ? wanted : ["-p", "codebot-tauri-shell"])],
  {
    cwd: repo,
    stdio: "inherit",
    env: {
      CARGO_TARGET_DIR: join(folder, "target"),
      ...process.env,
      [`CC_${variable}`]: compiler,
      [`CXX_${variable}`]: compiler,
      [`AR_${variable}`]: archiver,
      PKG_CONFIG: standIn("pkg-config", PKG_CONFIG),
      PKG_CONFIG_ALLOW_CROSS: "1",
    },
  },
);
if (check.error) throw check.error;
process.exit(check.status ?? 1);
