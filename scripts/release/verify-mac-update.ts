// Checks the Mac update files that scripts/release/mac-local.sh (and CI) produce, with no extra tools:
//
//   bun scripts/release/verify-mac-update.ts --dir <out dir> --version <x.y.z> --pubkey <base64 public key text>
//     [--repository <owner/name>]
//
// - tauri-latest.json: version, darwin-aarch64 URL, and signature equal to the .sig file beside the archive;
// - the minisign signature of the .app.tar.gz, verified against the updater public key (Ed25519, BLAKE2b prehash,
//   and the global signature of the trusted comment);
// - latest-mac.yml: version, file name, size and SHA-512 of the ZIP.
import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";

const SPKI_ED25519_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

function fail(message: string): never {
  throw new Error(message);
}

function minisignLines(text: string): string[] {
  return text.split(/\r?\n/u).filter((line) => line.length > 0);
}

function publicKey(base64Text: string): { keyId: Buffer; key: ReturnType<typeof createPublicKey> } {
  const lines = minisignLines(Buffer.from(base64Text.trim(), "base64").toString("utf8"));
  const raw = Buffer.from(lines[1] ?? "", "base64");
  if (raw.length !== 42 || raw.subarray(0, 2).toString("latin1") !== "Ed")
    fail("The public key is not a minisign key.");
  const key = createPublicKey({
    key: Buffer.concat([SPKI_ED25519_PREFIX, raw.subarray(10)]),
    format: "der",
    type: "spki",
  });
  return { keyId: raw.subarray(2, 10), key };
}

export function verifyMinisign(sigFileText: string, data: Buffer, pubkey: string): string {
  const { keyId, key } = publicKey(pubkey);
  const lines = minisignLines(Buffer.from(sigFileText.trim(), "base64").toString("utf8"));
  const sig = Buffer.from(lines[1] ?? "", "base64");
  const trusted = lines[2] ?? "";
  const globalSig = Buffer.from(lines[3] ?? "", "base64");
  if (sig.length !== 74 || globalSig.length !== 64 || !trusted.startsWith("trusted comment: ")) {
    fail("The .sig file is not a minisign signature.");
  }
  const algorithm = sig.subarray(0, 2).toString("latin1");
  if (algorithm !== "ED" && algorithm !== "Ed") fail(`Unknown signature algorithm ${algorithm}.`);
  if (!sig.subarray(2, 10).equals(keyId)) fail("The signature was made with another key than the updater public key.");
  const message = algorithm === "ED" ? createHash("blake2b512").update(data).digest() : data;
  if (!verify(null, message, key, sig.subarray(10))) fail("The minisign signature does not match the archive.");
  const globalMessage = Buffer.concat([sig.subarray(10), Buffer.from(trusted.slice("trusted comment: ".length))]);
  if (!verify(null, globalMessage, key, globalSig)) fail("The trusted comment signature does not match.");
  return trusted.slice("trusted comment: ".length);
}

function main(): void {
  const { values } = parseArgs({
    options: {
      dir: { type: "string" },
      version: { type: "string" },
      pubkey: { type: "string" },
      repository: { type: "string", default: "ibrahimbisen/CodeBot" },
    },
    strict: true,
  });
  if (!values.dir || !values.version || !values.pubkey) fail("Usage: --dir <dir> --version <x.y.z> --pubkey <key>");
  const { dir, version, pubkey, repository } = values;
  const archiveName = `CodeBot-${version}-arm64.app.tar.gz`;
  const zipName = `CodeBot-${version}-arm64.zip`;

  const feed = JSON.parse(readFileSync(join(dir, "tauri-latest.json"), "utf8"));
  if (!isDynamicRecord(feed)) fail("tauri-latest.json is not an object.");
  if (feed.version !== version) fail(`tauri-latest.json version is ${String(feed.version)}, not ${version}.`);
  const platforms = feed.platforms;
  const platform = isDynamicRecord(platforms) ? platforms["darwin-aarch64"] : undefined;
  if (!isDynamicRecord(platform)) fail("tauri-latest.json has no darwin-aarch64 entry.");
  const expectedUrl = `https://github.com/${repository}/releases/download/v${version}/${archiveName}`;
  if (platform.url !== expectedUrl) fail(`tauri-latest.json URL is ${String(platform.url)}, not ${expectedUrl}.`);
  const sigText = readFileSync(join(dir, `${archiveName}.sig`), "utf8");
  if (!isString(platform.signature) || platform.signature.trim() !== sigText.trim())
    fail("tauri-latest.json signature differs from the .sig file.");
  const comment = verifyMinisign(sigText, readFileSync(join(dir, archiveName)), pubkey);
  process.stdout.write(
    `tauri-latest.json: version, URL and signature match; minisign signature verified (${comment}).\n`,
  );

  const yml = readFileSync(join(dir, "latest-mac.yml"), "utf8");
  const zip = readFileSync(join(dir, zipName));
  const expected = [
    `version: ${version}`,
    `path: ${zipName}`,
    `sha512: ${createHash("sha512").update(zip).digest("base64")}`,
    `    size: ${statSync(join(dir, zipName)).size}`,
  ];
  for (const line of expected) if (!yml.includes(line)) fail(`latest-mac.yml lacks: ${line}`);
  process.stdout.write("latest-mac.yml: version, file name, size and SHA-512 match the ZIP.\n");
}

if (import.meta.main) main();
