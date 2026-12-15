// Loads the built CodeBot launch catalog (Skills and Agents of marketplace/production-catalog) into the account
// database and the bundle folder of the service. The service runs it at start when
// <ACCOUNT_DATA_DIR>/marketplace-catalog has a built catalog; the command runs it while the service runs:
//
//   bun run --cwd apps/auth-api marketplace-seed [catalog folder]
//
// The catalog folder is the output of `bun run marketplace:build` (catalog.json, agents.json, skills/). The default
// is <ACCOUNT_DATA_DIR>/marketplace-catalog. A run with the catalog that was seeded last changes nothing. Repeating a
// version keeps install counts and Featured and Verified choices; a new listing is "Verified by CodeBot"; an older catalog never replaces a newer approved version.
import type { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import {
  createPublicationSql,
  readPublication,
  remoteBundleKey,
  remoteIconKey,
} from "../server/marketplace-publication";
import { FileBucket } from "./runtime/file-bucket";
import { openSqliteDatabase } from "./runtime/sqlite-d1";

export const MARKETPLACE_CATALOG_FOLDER = "marketplace-catalog";
const SEEDED_MARKER = "marketplace-catalog.seeded";

export function marketplaceBundleFolder(dataDir: string): string {
  return join(dataDir, "blobs", "skills");
}

export interface MarketplaceSeedResult {
  catalogVersion: string;
  skills: number;
  agents: number;
  retiredAgents: number;
  changed: boolean;
}

export class MarketplaceSeedError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "MarketplaceSeedError";
  }
}

async function catalogFingerprint(catalogDir: string): Promise<string> {
  const hash = createHash("sha256");
  for (const name of ["catalog.json", "agents.json"]) hash.update(await readFile(join(catalogDir, name)));
  return hash.digest("hex");
}

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

export async function seedMarketplaceCatalog(input: {
  sqlite: Database;
  dataDir: string;
  catalogDir: string;
  now?: number;
  force?: boolean;
}): Promise<MarketplaceSeedResult> {
  const { sqlite, dataDir, catalogDir } = input;
  if (!existsSync(join(catalogDir, "catalog.json")) || !existsSync(join(catalogDir, "agents.json"))) {
    throw new MarketplaceSeedError(`The folder ${catalogDir} has no built catalog (catalog.json and agents.json).`);
  }
  const publication = await readPublication(catalogDir);
  const summary = {
    catalogVersion: publication.catalogVersion,
    skills: publication.skills.length,
    agents: publication.agents.length,
    retiredAgents: publication.retiredAgents.length,
  };
  const fingerprint = await catalogFingerprint(catalogDir);
  const markerPath = join(dataDir, SEEDED_MARKER);
  const seeded = existsSync(markerPath) ? readFileSync(markerPath, "utf8").trim() : null;
  if (!input.force && seeded === fingerprint) return { ...summary, changed: false };

  const bundles = new FileBucket(marketplaceBundleFolder(dataDir));
  for (const skill of publication.skills) {
    const bundle = new Uint8Array(await readFile(join(catalogDir, skill.bundle)));
    if (sha256(bundle) !== skill.bundleSha256) {
      throw new MarketplaceSeedError(`The bundle of the skill ${skill.slug} does not match its checksum.`);
    }
    const icon = new Uint8Array(await readFile(join(catalogDir, skill.icon)));
    await bundles.put(remoteBundleKey(skill), bundle, { httpMetadata: { contentType: "application/zip" } });
    await bundles.put(remoteIconKey(skill), icon, { httpMetadata: { contentType: "image/svg+xml" } });
  }

  // The connection keeps foreign keys on; the pragma has no effect inside the transaction.
  const statements = createPublicationSql(publication, input.now ?? Date.now(), { verified: true }).replace(
    /^PRAGMA foreign_keys = ON;\n/u,
    "",
  );
  sqlite.exec("BEGIN IMMEDIATE");
  try {
    sqlite.exec(statements);
    sqlite.exec("COMMIT");
  } catch (error) {
    if (sqlite.inTransaction) sqlite.exec("ROLLBACK");
    throw error;
  }
  writeFileSync(markerPath, `${fingerprint}\n`, { mode: 0o600 });
  return { ...summary, changed: true };
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const force = args.includes("--force");
  const rest = args.filter((arg) => arg !== "--force");
  if (rest.length > 1 || rest[0] === "--help") {
    process.stderr.write("Usage: marketplace-seed [--force] [catalog folder]\n");
    process.exit(rest[0] === "--help" ? 0 : 1);
  }
  const dataDir = process.env.ACCOUNT_DATA_DIR?.trim();
  if (!dataDir) {
    process.stderr.write("Set ACCOUNT_DATA_DIR.\n");
    process.exit(1);
  }
  const catalogDir = rest[0] ?? join(dataDir, MARKETPLACE_CATALOG_FOLDER);
  const sqlite = openSqliteDatabase(join(dataDir, "account.sqlite"));
  try {
    const result = await seedMarketplaceCatalog({ sqlite, dataDir, catalogDir, force });
    process.stdout.write(
      result.changed
        ? `Seeded catalog ${result.catalogVersion}: ${result.skills} skills, ${result.agents} agents, ${result.retiredAgents} retired agents unlisted.\n`
        : `Catalog ${result.catalogVersion} is already seeded (${result.skills} skills, ${result.agents} agents).\n`,
    );
  } catch (error) {
    process.stderr.write(`The catalog was not seeded: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  } finally {
    sqlite.close();
  }
}

if (import.meta.main) await main();
