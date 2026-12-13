// Packages a built, signed Tauri `OpenBot Code.app` for the release feeds:
//
//   bun scripts/package-tauri-mac.ts --app <OpenBot Code.app> --version <x.y.z> --out <dir>
//     [--updater-archive <OpenBot Code.app.tar.gz>] [--notes <text>] [--date <ISO time>] [--repository <owner/name>]
//
// Writes into <dir>:
//   OpenBot-Code-<version>-arm64.zip   `ditto -c -k --keepParent` of the .app (what electron-updater downloads and
//                                      hands to Squirrel.Mac, so an installed Electron app can update to this one)
//   latest-mac.yml                     electron-updater's feed for that ZIP (same fields as electron-builder writes)
// and, with --updater-archive (the `.app.tar.gz` of `createUpdaterArtifacts`, with its `.sig` beside it):
//   OpenBot-Code-<version>-arm64.app.tar.gz, ...app.tar.gz.sig
//   tauri-latest.json                  the Tauri updater's feed (platform darwin-aarch64, url, signature)
// File names have no spaces, as electron-builder's artifactName: GitHub changes spaces in asset names.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";

export const DEFAULT_REPOSITORY = "ibrahimbisen/CodeBot";

export function zipName(version: string): string {
  return `OpenBot-Code-${version}-arm64.zip`;
}

export function archiveName(version: string): string {
  return `OpenBot-Code-${version}-arm64.app.tar.gz`;
}

export function sha512Base64(bytes: Uint8Array): string {
  return createHash("sha512").update(bytes).digest("base64");
}

/** electron-updater's `latest-mac.yml`, as electron-builder writes it (js-yaml: `releaseDate` in single quotes). */
export function latestMacYml(input: {
  version: string;
  fileName: string;
  sha512: string;
  size: number;
  releaseDate: string;
}): string {
  return [
    `version: ${input.version}`,
    "files:",
    `  - url: ${input.fileName}`,
    `    sha512: ${input.sha512}`,
    `    size: ${input.size}`,
    `path: ${input.fileName}`,
    `sha512: ${input.sha512}`,
    `releaseDate: '${input.releaseDate}'`,
    "",
  ].join("\n");
}

/** The Tauri updater's static feed. `signature` is the content of the `.sig` file. */
export function tauriLatestJson(input: {
  version: string;
  notes: string;
  pubDate: string;
  url: string;
  signature: string;
}): string {
  const feed = {
    version: input.version,
    notes: input.notes,
    pub_date: input.pubDate,
    platforms: { "darwin-aarch64": { signature: input.signature.trim(), url: input.url } },
  };
  return `${JSON.stringify(feed, null, 2)}\n`;
}

export function releaseAssetUrl(repository: string, version: string, fileName: string): string {
  return `https://github.com/${repository}/releases/download/v${version}/${fileName}`;
}

function checkVersion(version: string): string {
  if (!/^\d+\.\d+\.\d+$/u.test(version)) throw new Error(`The version ${version} is not major.minor.patch.`);
  return version;
}

function main(): void {
  const { values } = parseArgs({
    options: {
      app: { type: "string" },
      version: { type: "string" },
      out: { type: "string" },
      "updater-archive": { type: "string" },
      notes: { type: "string", default: "" },
      date: { type: "string" },
      repository: { type: "string", default: DEFAULT_REPOSITORY },
    },
    strict: true,
  });
  if (!values.app || !values.version || !values.out) {
    throw new Error(
      "Usage: bun scripts/package-tauri-mac.ts --app <.app> --version <x.y.z> --out <dir> [--updater-archive <.app.tar.gz>]",
    );
  }
  const version = checkVersion(values.version);
  const date = new Date(values.date ?? Date.now()).toISOString();
  const app = resolve(values.app);
  const out = resolve(values.out);
  mkdirSync(out, { recursive: true });

  const zip = join(out, zipName(version));
  const ditto = spawnSync("ditto", ["-c", "-k", "--keepParent", app, zip], { stdio: "inherit" });
  if (ditto.status !== 0) throw new Error(`ditto failed with status ${String(ditto.status)}.`);
  const zipBytes = readFileSync(zip);
  writeFileSync(
    join(out, "latest-mac.yml"),
    latestMacYml({
      version,
      fileName: basename(zip),
      sha512: sha512Base64(zipBytes),
      size: statSync(zip).size,
      releaseDate: date,
    }),
  );

  if (values["updater-archive"]) {
    const source = resolve(values["updater-archive"]);
    const archive = join(out, archiveName(version));
    copyFileSync(source, archive);
    copyFileSync(`${source}.sig`, `${archive}.sig`);
    writeFileSync(
      join(out, "tauri-latest.json"),
      tauriLatestJson({
        version,
        notes: values.notes ?? "",
        pubDate: date,
        url: releaseAssetUrl(values.repository ?? DEFAULT_REPOSITORY, version, basename(archive)),
        signature: readFileSync(`${archive}.sig`, "utf8"),
      }),
    );
  }
}

if (import.meta.main) main();
