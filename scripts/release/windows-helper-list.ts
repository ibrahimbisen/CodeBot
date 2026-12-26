#!/usr/bin/env bun

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const APP_PROGRAM = "codebot-tauri-shell.exe";
const SERVICE_PROGRAM = "codebot-lock-screen-service.exe";
const BEFORE_SIGN_IN_PROGRAM = "codebot-before-sign-in.exe";
const LIST = "app-release.json";
const SIGNATURE = `${LIST}.sig`;
const BUNDLE_MARKER = "__TAURI_BUNDLE_TYPE_VAR_";

function listedHash(path: string): string {
  const program = readFileSync(path);
  for (let at = program.indexOf(BUNDLE_MARKER); at >= 0; at = program.indexOf(BUNDLE_MARKER, at + 1)) {
    const kind = program.subarray(at + BUNDLE_MARKER.length, at + BUNDLE_MARKER.length + 3);
    if (/^[A-Z]{3}$/.test(kind.toString("latin1"))) kind.write("UNK", "latin1");
  }
  return createHash("sha256").update(program).digest("hex");
}

function run(program: string, args: string[], failure: string): void {
  if (spawnSync(program, args, { stdio: ["ignore", "ignore", "inherit"] }).status !== 0) throw new Error(failure);
}

const root = resolve(import.meta.dirname, "../..");
const staged = join(root, ".codebot-build/tauri-resources/lock-screen");

if (!process.env.TAURI_SIGNING_PRIVATE_KEY) {
  process.stdout.write("No signing key: this build gets no signed list for the lock screen part.\n");
  process.exit(0);
}

const target = resolve(root, process.env.CARGO_TARGET_DIR ?? "target");
const triple = process.env.TAURI_ENV_TARGET_TRIPLE ?? "";
const app = [join(target, "release", APP_PROGRAM), join(target, triple, "release", APP_PROGRAM)].find((path) =>
  existsSync(path),
);
if (!app) throw new Error(`${APP_PROGRAM} is not built.`);
const service = join(staged, SERVICE_PROGRAM);
const beforeSignIn = join(staged, BEFORE_SIGN_IN_PROGRAM);
const manifest: { version?: string } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
const version = manifest.version ?? "";
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error("The version of the app is not X.Y.Z.");

const list = join(staged, LIST);
writeFileSync(
  list,
  JSON.stringify({
    product: "codebot-windows-app",
    version,
    files: {
      [APP_PROGRAM]: listedHash(app),
      [SERVICE_PROGRAM]: listedHash(service),
      [BEFORE_SIGN_IN_PROGRAM]: listedHash(beforeSignIn),
    },
  }),
);
run(
  "node",
  [join(root, "tools/tauri-cli/node_modules/@tauri-apps/cli/tauri.js"), "signer", "sign", list],
  "The list for the lock screen part was not signed.",
);

const installed = mkdtempSync(join(tmpdir(), "helper-list-"));
try {
  copyFileSync(app, join(installed, APP_PROGRAM));
  for (const name of [SERVICE_PROGRAM, BEFORE_SIGN_IN_PROGRAM, LIST, SIGNATURE])
    copyFileSync(join(staged, name), join(installed, name));
  run(service, ["verify", installed], "The lock screen part does not accept the signed list of this build.");
} finally {
  rmSync(installed, { recursive: true, force: true });
}
process.stdout.write(`The lock screen part accepts the signed list of version ${version}.\n`);
