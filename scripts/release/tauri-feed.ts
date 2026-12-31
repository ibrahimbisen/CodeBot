// The Tauri updater feed (`tauri-latest.json`) of a release, shared by the Mac build (scripts/release/mac-local.sh,
// on the developer's Mac) and the Windows build (release.yml `build-windows`, on GitHub). Each build adds only its own
// platform entry and keeps the entries of the other one, so the build that uploads second keeps both.
//
//   bun scripts/release/tauri-feed.ts package-windows --installer <CodeBot_x.y.z_x64-setup.exe> --version <x.y.z>
//       --out <dir> --pubkey <base64 public key text> [--notes <text>] [--repository <owner/name>]
//     Writes CodeBot-<version>-x64.exe (+ .sig), latest.yml (for the download page and old Electron apps) and
//     tauri-latest.json (windows-x86_64 only). Verifies the minisign signature against the updater public key first.
//   bun scripts/release/tauri-feed.ts package-linux --appimage <x.AppImage> --deb <x.deb> --version <x.y.z> --out <dir>
//       --pubkey <key> [--notes <text>] [--repository <owner/name>]
//     Writes CodeBot-<version>-x86_64.AppImage (+ .sig), CodeBot-<version>-amd64.deb and tauri-latest.json (linux-x86_64).
//   bun scripts/release/tauri-feed.ts publish --tag v<x.y.z> --file <tauri-latest.json> [--repository <owner/name>]
//     Merges the platform entries of <file> into the tauri-latest.json of the release and uploads it. Then reads it
//     back after a pause and repeats when another upload removed an entry of <file>, or an entry that an earlier
//     read of the feed had, in between (5 attempts). With --restore-mac, a missing darwin-aarch64 entry is built again
//     from the Mac files of the release (CodeBot-<version>-arm64.app.tar.gz and its .sig).
//   bun scripts/release/tauri-feed.ts check --tag v<x.y.z> --require darwin-aarch64,windows-x86_64 [--repository ...]
//     Exit code 0 when the tauri-latest.json of the release has the version of the tag and every named platform.
//   bun scripts/release/tauri-feed.ts carry-manifests --out <dir> [--repository <owner/name>]
//     For a release with Mac files only: writes latest.yml and latest-linux.yml of the newest release that has them, with
//     full download addresses, so Windows and Linux apps that read the latest release see their last version and no error.
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { DEFAULT_REPOSITORY, latestMacYml, releaseAssetUrl, sha512Base64 } from "../package-tauri-mac";
import { verifyMinisign } from "./verify-mac-update";

export const FEED_NAME = "tauri-latest.json";
export const WINDOWS_PLATFORM = "windows-x86_64";

export interface PlatformEntry {
  readonly signature: string;
  readonly url: string;
}

export interface Feed {
  readonly version: string;
  readonly notes: string;
  readonly pub_date: string;
  readonly platforms: Readonly<Record<string, PlatformEntry>>;
}

export const MAC_PLATFORM = "darwin-aarch64";

export function macArchiveName(version: string): string {
  return `CodeBot-${version}-arm64.app.tar.gz`;
}

export function windowsInstallerName(version: string): string {
  return `CodeBot-${version}-x64.exe`;
}

export const LINUX_PLATFORM = "linux-x86_64";
export const LINUX_DEB_PLATFORM = "linux-x86_64-deb";

export function linuxAppImageName(version: string): string {
  return `CodeBot-${version}-x86_64.AppImage`;
}

export function linuxDebName(version: string): string {
  return `CodeBot-${version}-amd64.deb`;
}

/** A feed with a version and only valid platform entries, or undefined. */
export function parseFeed(text: string | undefined): Feed | undefined {
  if (text === undefined) return undefined;
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return undefined;
  }
  if (!isDynamicRecord(value) || typeof value.version !== "string" || !isDynamicRecord(value.platforms))
    return undefined;
  const platforms: Record<string, PlatformEntry> = {};
  for (const [name, entry] of Object.entries(value.platforms)) {
    if (isDynamicRecord(entry) && typeof entry.url === "string" && typeof entry.signature === "string") {
      platforms[name] = { signature: entry.signature, url: entry.url };
    }
  }
  return {
    version: value.version,
    notes: typeof value.notes === "string" ? value.notes : "",
    pub_date: typeof value.pub_date === "string" ? value.pub_date : "",
    platforms,
  };
}

/** The entries of `add` over those of `base`. A base of another version is dropped (it belongs to no build of this release). */
export function mergeFeeds(base: Feed | undefined, add: Feed): Feed {
  const kept = base && base.version === add.version ? base.platforms : {};
  const platforms: Record<string, PlatformEntry> = {};
  for (const name of [...Object.keys(kept), ...Object.keys(add.platforms)].sort()) {
    const entry = add.platforms[name] ?? kept[name];
    if (entry) platforms[name] = entry;
  }
  return { version: add.version, notes: add.notes, pub_date: add.pub_date, platforms };
}

/** The platforms of `want` that `feed` lacks or has with another URL or signature. */
export function missingEntries(feed: Feed | undefined, want: Feed): string[] {
  return Object.entries(want.platforms)
    .filter(([name, entry]) => {
      const have = feed?.version === want.version ? feed.platforms[name] : undefined;
      return !have || have.url !== entry.url || have.signature.trim() !== entry.signature.trim();
    })
    .map(([name]) => name);
}

export function feedText(feed: Feed): string {
  return `${JSON.stringify(feed, null, 2)}\n`;
}

function fail(message: string): never {
  throw new Error(message);
}

function gh(args: string[]): { ok: boolean; stderr: string } {
  const result = spawnSync("gh", args, { encoding: "utf8", stdio: ["ignore", "inherit", "pipe"] });
  return { ok: result.status === 0, stderr: result.stderr ?? "" };
}

/** The tauri-latest.json of the release, or undefined when the release has none. */
function downloadFeed(tag: string, repository: string): Feed | undefined {
  const dir = mkdtempSync(join(tmpdir(), "tauri-feed-"));
  try {
    const result = gh(["release", "download", tag, "--repo", repository, "--pattern", FEED_NAME, "--dir", dir]);
    if (!result.ok) {
      if (/no assets (match|to download)/iu.test(result.stderr)) return undefined;
      fail(`gh release download ${tag} ${FEED_NAME} failed: ${result.stderr.trim()}`);
    }
    return parseFeed(readFileSync(join(dir, FEED_NAME), "utf8"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** The Mac entry, built from the uploaded Mac archive signature of the release, or undefined when the release has none. */
function macEntryFromAssets(tag: string, repository: string, version: string): PlatformEntry | undefined {
  const dir = mkdtempSync(join(tmpdir(), "tauri-feed-"));
  try {
    const name = macArchiveName(version);
    const result = gh(["release", "download", tag, "--repo", repository, "--pattern", `${name}.sig`, "--dir", dir]);
    if (!result.ok) return undefined;
    const signature = readFileSync(join(dir, `${name}.sig`), "utf8").trim();
    return signature ? { signature, url: releaseAssetUrl(repository, version, name) } : undefined;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function uploadFeed(tag: string, repository: string, feed: Feed): void {
  const dir = mkdtempSync(join(tmpdir(), "tauri-feed-"));
  try {
    writeFileSync(join(dir, FEED_NAME), feedText(feed));
    const result = gh(["release", "upload", tag, join(dir, FEED_NAME), "--repo", repository, "--clobber"]);
    if (!result.ok) fail(`gh release upload ${tag} ${FEED_NAME} failed: ${result.stderr.trim()}`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function checkVersion(version: string): string {
  if (!/^\d+\.\d+\.\d+$/u.test(version)) fail(`The version ${version} is not major.minor.patch.`);
  return version;
}

function packageWindows(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: {
      installer: { type: "string" },
      version: { type: "string" },
      out: { type: "string" },
      pubkey: { type: "string" },
      notes: { type: "string", default: "" },
      repository: { type: "string", default: DEFAULT_REPOSITORY },
    },
    strict: true,
  });
  if (!values.installer || !values.version || !values.out || !values.pubkey) {
    fail("Usage: package-windows --installer <setup.exe> --version <x.y.z> --out <dir> --pubkey <key>");
  }
  const version = checkVersion(values.version);
  const repository = values.repository ?? DEFAULT_REPOSITORY;
  const out = resolve(values.out);
  mkdirSync(out, { recursive: true });
  const name = windowsInstallerName(version);
  const installer = join(out, name);
  copyFileSync(resolve(values.installer), installer);
  copyFileSync(`${resolve(values.installer)}.sig`, `${installer}.sig`);
  const bytes = readFileSync(installer);
  const signature = readFileSync(`${installer}.sig`, "utf8").trim();
  const comment = verifyMinisign(signature, bytes, values.pubkey);
  process.stdout.write(`${name}: minisign signature verified (${comment}).\n`);
  const date = new Date().toISOString();
  writeFileSync(
    join(out, "latest.yml"),
    latestMacYml({
      version,
      fileName: name,
      sha512: sha512Base64(bytes),
      size: statSync(installer).size,
      releaseDate: date,
    }),
  );
  const feed: Feed = {
    version,
    notes: values.notes ?? "",
    pub_date: date,
    platforms: { [WINDOWS_PLATFORM]: { signature, url: releaseAssetUrl(repository, version, name) } },
  };
  writeFileSync(join(out, FEED_NAME), feedText(feed));
  process.stdout.write(`Wrote ${name}, ${name}.sig, latest.yml and ${FEED_NAME} in ${out}.\n`);
}

function packageLinux(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: {
      appimage: { type: "string" },
      deb: { type: "string" },
      version: { type: "string" },
      out: { type: "string" },
      pubkey: { type: "string" },
      notes: { type: "string", default: "" },
      repository: { type: "string", default: DEFAULT_REPOSITORY },
    },
    strict: true,
  });
  if (!values.appimage || !values.deb || !values.version || !values.out || !values.pubkey) {
    fail("Usage: package-linux --appimage <x.AppImage> --deb <x.deb> --version <x.y.z> --out <dir> --pubkey <key>");
  }
  const version = checkVersion(values.version);
  const repository = values.repository ?? DEFAULT_REPOSITORY;
  const out = resolve(values.out);
  mkdirSync(out, { recursive: true });
  const name = linuxAppImageName(version);
  const image = join(out, name);
  copyFileSync(resolve(values.appimage), image);
  copyFileSync(`${resolve(values.appimage)}.sig`, `${image}.sig`);
  copyFileSync(resolve(values.deb), join(out, linuxDebName(version)));
  const signature = readFileSync(`${image}.sig`, "utf8").trim();
  const comment = verifyMinisign(signature, readFileSync(image), values.pubkey);
  process.stdout.write(`${name}: minisign signature verified (${comment}).\n`);
  const debName = linuxDebName(version);
  const debSignature = readFileSync(`${resolve(values.deb)}.sig`, "utf8").trim();
  const debComment = verifyMinisign(debSignature, readFileSync(join(out, debName)), values.pubkey);
  process.stdout.write(`${debName}: minisign signature verified (${debComment}).\n`);
  const feed: Feed = {
    version,
    notes: values.notes ?? "",
    pub_date: new Date().toISOString(),
    platforms: {
      [LINUX_PLATFORM]: { signature, url: releaseAssetUrl(repository, version, name) },
      [LINUX_DEB_PLATFORM]: { signature: debSignature, url: releaseAssetUrl(repository, version, debName) },
    },
  };
  writeFileSync(join(out, FEED_NAME), feedText(feed));
  process.stdout.write(`Wrote ${name}, ${name}.sig, ${linuxDebName(version)} and ${FEED_NAME} in ${out}.\n`);
}

function publish(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: {
      tag: { type: "string" },
      file: { type: "string" },
      repository: { type: "string", default: DEFAULT_REPOSITORY },
      attempts: { type: "string", default: "5" },
      "restore-mac": { type: "boolean", default: false },
    },
    strict: true,
  });
  if (!values.tag || !values.file) fail("Usage: publish --tag v<x.y.z> --file <tauri-latest.json>");
  const { tag } = values;
  const repository = values.repository ?? DEFAULT_REPOSITORY;
  const want = parseFeed(readFileSync(values.file, "utf8")) ?? fail(`${values.file} is not a Tauri feed.`);
  if (`v${want.version}` !== tag) fail(`${values.file} has version ${want.version}, not the version of ${tag}.`);
  const attempts = Number(values.attempts);
  // Every entry that any read of the feed had must stay in it: a build that read the feed before another build wrote
  // must not remove the entry of that build.
  let known: Feed = want;
  for (let attempt = 1; attempt <= attempts; attempt++) {
    let back: Feed | undefined;
    try {
      const before = downloadFeed(tag, repository);
      known = mergeFeeds(before, mergeFeeds(known, want));
      uploadFeed(tag, repository, known);
      // Another build can read the old feed before this upload and write after it. Read back after a pause.
      Bun.sleepSync(10_000 + Math.floor(Math.random() * 5_000));
      back = downloadFeed(tag, repository);
      if (values["restore-mac"] && !back?.platforms[MAC_PLATFORM] && !known.platforms[MAC_PLATFORM]) {
        const entry = macEntryFromAssets(tag, repository, want.version);
        if (entry) {
          process.stderr.write(
            `Attempt ${attempt}: the Mac entry is not in the feed; building it from the Mac files.\n`,
          );
          known = mergeFeeds(known, { ...want, platforms: { [MAC_PLATFORM]: entry } });
        }
      }
    } catch (error) {
      // Two `--clobber` uploads at the same time can fail (HTTP 404 or 422): wait and merge again.
      process.stderr.write(`Attempt ${attempt}: ${error instanceof Error ? error.message : String(error)}\n`);
      Bun.sleepSync(5_000 + Math.floor(Math.random() * 10_000));
      continue;
    }
    const missing = missingEntries(back, known);
    if (missing.length === 0) {
      process.stdout.write(`${tag} ${FEED_NAME}: ${Object.keys(back?.platforms ?? {}).join(", ")}\n`);
      return;
    }
    process.stderr.write(`Attempt ${attempt}: ${FEED_NAME} of ${tag} lacks ${missing.join(", ")}; uploading again.\n`);
  }
  fail(`${FEED_NAME} of ${tag} still lacks an entry after ${attempts} attempts.`);
}

function check(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: {
      tag: { type: "string" },
      require: { type: "string" },
      repository: { type: "string", default: DEFAULT_REPOSITORY },
    },
    strict: true,
  });
  if (!values.tag || !values.require) fail("Usage: check --tag v<x.y.z> --require <platform,...>");
  const feed = downloadFeed(values.tag, values.repository ?? DEFAULT_REPOSITORY);
  const lacking = values.require
    .split(",")
    .filter((name) => !feed || `v${feed.version}` !== values.tag || !feed.platforms[name]);
  if (lacking.length > 0) {
    process.stdout.write(`${FEED_NAME} of ${values.tag} lacks: ${lacking.join(", ")}\n`);
    process.exit(1);
  }
  process.stdout.write(`${FEED_NAME} of ${values.tag} has: ${Object.keys(feed?.platforms ?? {}).join(", ")}\n`);
}

export const CARRIED_MANIFESTS = ["latest.yml", "latest-linux.yml"] as const;

/** `path:` stays a file name: the Linux server script accepts nothing else. electron-updater reads `files[].url`. */
export function carriedManifest(text: string, repository: string, tag: string): string {
  return text.replace(
    /^(\s*-\s+url:\s*)(?!https:\/\/)(\S+)\s*$/gmu,
    (_line, start: string, name: string) => `${start}${releaseAssetUrl(repository, tag.replace(/^v/u, ""), name)}`,
  );
}

function carryManifests(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: { out: { type: "string" }, repository: { type: "string", default: DEFAULT_REPOSITORY } },
    strict: true,
  });
  if (!values.out) fail("Usage: carry-manifests --out <dir>");
  const repository = values.repository ?? DEFAULT_REPOSITORY;
  const out = resolve(values.out);
  mkdirSync(out, { recursive: true });
  const listed = spawnSync(
    "gh",
    [
      "api",
      `repos/${repository}/releases?per_page=100`,
      "--jq",
      ".[]|select((.draft or .prerelease)|not)|{tag:.tag_name,files:[.assets[].name]}",
    ],
    { encoding: "utf8" },
  );
  if (listed.status !== 0) fail(`Cannot list the releases: ${listed.stderr.trim()}`);
  const releases = listed.stdout
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line): { tag: string; files: string[] } => JSON.parse(line));
  for (const name of CARRIED_MANIFESTS) {
    const release = releases.find(({ files }) => files.includes(name));
    if (!release) fail(`None of the last ${releases.length} releases has ${name}.`);
    const result = gh([
      "release",
      "download",
      release.tag,
      "--repo",
      repository,
      "--pattern",
      name,
      "--dir",
      out,
      "--clobber",
    ]);
    if (!result.ok) fail(`Cannot download ${name} of ${release.tag}: ${result.stderr.trim()}`);
    const path = join(out, name);
    writeFileSync(path, carriedManifest(readFileSync(path, "utf8"), repository, release.tag));
    process.stdout.write(`${name}: carried from ${release.tag}\n`);
  }
}

function main(): void {
  const [command, ...rest] = process.argv.slice(2);
  if (command === "package-windows") packageWindows(rest);
  else if (command === "package-linux") packageLinux(rest);
  else if (command === "publish") publish(rest);
  else if (command === "check") check(rest);
  else if (command === "carry-manifests") carryManifests(rest);
  else fail("Usage: bun scripts/release/tauri-feed.ts package-windows|package-linux|publish|check|carry-manifests ...");
}

if (import.meta.main) main();
