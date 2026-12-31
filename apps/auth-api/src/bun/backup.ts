// Makes one checked copy of the account data. Nothing starts it: see `remote/BACKUP.md`. The service can run meanwhile.
//
//   bun run --cwd apps/auth-api backup --to <folder> [--keep <1-365>]
//
// ACCOUNT_DATA_DIR selects the data folder. Each run makes `<folder>/account-<UTC time>/` with `account.sqlite` and
// `blobs`, then removes the oldest copies over the number of `--keep` (default 14). It prints no account data.
import { Database } from "bun:sqlite";
import { randomUUID } from "node:crypto";
import { chmod, copyFile, mkdir, open, readdir, realpath, rename, rm, stat } from "node:fs/promises";
import { join, relative, resolve } from "node:path";

const DATABASE_FILE = "account.sqlite";
const COPY_PATTERN = /^account-[0-9]{8}T[0-9]{6}Z$/u;
const PARTIAL_PREFIX = ".account-partial-";
const PARTIAL_LEFT_MS = 24 * 60 * 60_000;
const DEFAULT_KEEP = 14;
const MAXIMUM_KEEP = 365;

export class BackupError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "BackupError";
  }
}

export interface BackupResult {
  folder: string;
  accounts: number;
  bytes: number;
  removed: string[];
}

function copyName(now: number): string {
  return `account-${new Date(now).toISOString().slice(0, 19).replaceAll("-", "").replaceAll(":", "")}Z`;
}

/** Reads the whole copy. A copy that SQLite does not accept never replaces an older one. */
function checkCopy(file: string): number {
  const copy = new Database(file, { readonly: true });
  try {
    const rows = copy.query<{ integrity_check: string }, []>("PRAGMA integrity_check").all();
    if (rows.length !== 1 || rows[0]?.integrity_check !== "ok") {
      throw new BackupError("The copy is damaged. The older copies were kept.");
    }
    return copy.query<{ accounts: number }, []>("SELECT COUNT(*) AS accounts FROM users").get()?.accounts ?? 0;
  } finally {
    copy.close();
  }
}

/** The service can replace or delete a picture meanwhile: a file that is gone or not complete (`tmp-`) is left out. */
async function copyFiles(from: string, to: string): Promise<void> {
  await mkdir(to, { mode: 0o700 });
  for (const entry of await readdir(from, { withFileTypes: true })) {
    if (entry.isDirectory()) await copyFiles(join(from, entry.name), join(to, entry.name));
    if (!entry.isFile() || entry.name.startsWith("tmp-")) continue;
    await copyFile(join(from, entry.name), join(to, entry.name)).catch((error: unknown) => {
      if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) throw error;
    });
  }
}

async function flush(path: string): Promise<void> {
  const handle = await open(path, "r");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
}

function refuseInside(blobs: string, target: string): void {
  if (relative(blobs, target).split("/")[0] !== "..") {
    throw new BackupError("Choose a folder outside `blobs`. A copy cannot hold itself.");
  }
}

async function removeOldPartials(target: string, now: number): Promise<void> {
  for (const name of await readdir(target)) {
    if (!name.startsWith(PARTIAL_PREFIX)) continue;
    const path = join(target, name);
    const found = await stat(path).catch(() => null);
    if (found && now - found.mtimeMs > PARTIAL_LEFT_MS) await rm(path, { recursive: true, force: true });
  }
}

export async function backupAccountData(input: {
  dataDir: string;
  target: string;
  keep: number;
  now?: number;
}): Promise<BackupResult> {
  const now = input.now ?? Date.now();
  if (!Number.isInteger(input.keep) || input.keep < 1 || input.keep > MAXIMUM_KEEP) {
    throw new BackupError(`Keep a whole number of copies from 1 to ${MAXIMUM_KEEP}.`);
  }
  const source = join(input.dataDir, DATABASE_FILE);
  if (!(await stat(source).catch(() => null))) throw new BackupError(`The data folder has no ${DATABASE_FILE}.`);
  refuseInside(join(resolve(input.dataDir), "blobs"), resolve(input.target));
  await mkdir(input.target, { recursive: true, mode: 0o700 });
  const target = await realpath(input.target);
  const blobs = join(await realpath(input.dataDir), "blobs");
  refuseInside(blobs, target);
  await removeOldPartials(target, now);
  const name = copyName(now);
  const folder = join(target, name);
  if (await stat(folder).catch(() => null)) throw new BackupError(`${name} exists already.`);
  const partial = join(target, `${PARTIAL_PREFIX}${randomUUID()}`);
  await mkdir(partial, { mode: 0o700 });
  try {
    const file = join(partial, DATABASE_FILE);
    // `VACUUM INTO` reads one state of the database, with the changes that are only in the -wal file, and does not
    // block the service. SQLite makes the file itself; only the owner can open the folder around it.
    const live = new Database(source, { readwrite: true, create: false });
    try {
      live.exec("PRAGMA busy_timeout = 5000");
      live.query("VACUUM INTO ?").run(file);
    } finally {
      live.close();
    }
    await chmod(file, 0o600);
    const accounts = checkCopy(file);
    if (await stat(blobs).catch(() => null)) {
      await copyFiles(blobs, join(partial, "blobs"));
    }
    await flush(file);
    await rename(partial, folder);
    await flush(target);
    const copies = (await readdir(target)).filter((entry) => COPY_PATTERN.test(entry)).sort();
    const removed = copies.slice(0, Math.max(0, copies.length - input.keep)).filter((entry) => entry !== name);
    for (const old of removed) await rm(join(target, old), { recursive: true, force: true });
    return { folder, accounts, bytes: (await stat(join(folder, DATABASE_FILE))).size, removed };
  } catch (error) {
    await rm(partial, { recursive: true, force: true });
    throw error;
  }
}

function fail(message: string): never {
  process.stderr.write(`${message}\n`);
  process.exit(1);
}

function readArguments(values: readonly string[]): { target: string; keep: number } {
  let target: string | null = null;
  let keep = DEFAULT_KEEP;
  for (let index = 0; index < values.length; index += 2) {
    const value = values[index + 1];
    if (values[index] === "--to" && value) target = value;
    else if (values[index] === "--keep" && value) keep = Number(value);
    else fail("Usage: backup --to <folder> [--keep <1-365>]");
  }
  if (!target) fail("Usage: backup --to <folder> [--keep <1-365>]");
  return { target: resolve(target), keep };
}

async function main(): Promise<void> {
  const { target, keep } = readArguments(process.argv.slice(2));
  const dataDir = process.env.ACCOUNT_DATA_DIR?.trim();
  if (!dataDir) fail("Set ACCOUNT_DATA_DIR.");
  const result = await backupAccountData({ dataDir, target, keep }).catch((error: unknown) =>
    fail(`No backup was made: ${error instanceof Error ? error.message : "unknown error"}`),
  );
  process.stdout.write(
    `The backup is complete and checked: ${result.folder} (${result.accounts} accounts, ${result.bytes} bytes of database, ${result.removed.length} old copies removed).\n`,
  );
}

if (import.meta.main) await main();
