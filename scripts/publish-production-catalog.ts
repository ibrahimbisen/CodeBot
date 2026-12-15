import { spawn } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDynamicRecord, isNumber } from "@codebot/contracts/runtime-values";
import { createCodeBotLogger, toLogValue } from "@codebot/logging";
import {
  createPublicationSql,
  owner,
  readPublication,
  remoteBundleKey,
  remoteIconKey,
} from "../apps/auth-api/src/server/marketplace-publication";
import { buildProductionCatalog } from "./build-production-catalog";

const logger = createCodeBotLogger("publish-production-catalog");

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const authApiRoot = join(projectRoot, "apps", "auth-api");
const executableSuffix = process.platform === "win32" ? ".exe" : "";
const wrangler = join(projectRoot, "node_modules", ".bin", `wrangler${executableSuffix}`);
const productionApiUrl = "https://api.codebot.example";
const productionDatabase = "codebot-auth";
const productionBucket = "codebot-skills";

export async function publishProductionCatalog(
  apply: boolean,
  target: "local" | "production" = "production",
): Promise<void> {
  const mode = target === "local" ? "--local" : "--remote";
  const bucket = target === "local" ? "codebot-skills-test" : productionBucket;
  const temporaryRoot = await mkdtemp(join(tmpdir(), "codebot-production-publish-"));
  try {
    const artifactRoot = join(temporaryRoot, "artifacts");
    await buildProductionCatalog(artifactRoot);
    const publication = await readPublication(artifactRoot);
    if (!apply) {
      process.stdout.write(
        `Dry run: ${publication.skills.length} skills and ${publication.agents.length} agents from ${publication.catalogVersion} are ready for ${target} under owner ${owner.name}.\n`,
      );
      if (publication.retiredAgents.length > 0) {
        process.stdout.write(`Retired agents to unlist: ${publication.retiredAgents.join(", ")}.\n`);
      }
      process.stdout.write(
        `No resources were changed. Add ${target === "local" ? "--local --apply" : "--apply --confirm-production"} to publish.\n`,
      );
      return;
    }

    if (target === "production") {
      const token = process.env.SKILLS_ADMIN_TOKEN;
      if (!token) throw new Error("SKILLS_ADMIN_TOKEN is required for production publication.");
      await verifyProductionAdmin(token);
    }

    for (const skill of publication.skills) {
      await run(wrangler, [
        "r2",
        "object",
        "put",
        `${bucket}/${remoteBundleKey(skill)}`,
        mode,
        "--file",
        join(artifactRoot, skill.bundle),
        "--content-type",
        "application/zip",
        "--force",
      ]);
      await run(wrangler, [
        "r2",
        "object",
        "put",
        `${bucket}/${remoteIconKey(skill)}`,
        mode,
        "--file",
        join(artifactRoot, skill.icon),
        "--content-type",
        "image/svg+xml",
        "--force",
      ]);
    }

    const sqlPath = join(temporaryRoot, "publish.sql");
    await writeFile(sqlPath, createPublicationSql(publication, Date.now()));
    await run(wrangler, ["d1", "execute", productionDatabase, mode, "--file", sqlPath, "--yes"]);
    process.stdout.write(
      `Published ${publication.skills.length} skills and ${publication.agents.length} agents to ${target} under owner ${owner.name}, and unlisted ${publication.retiredAgents.length} retired agents.\n`,
    );
  } finally {
    await rm(temporaryRoot, { recursive: true, force: true });
  }
}

interface CatalogListing {
  label: string;
  path: string;
  version: number;
}

export async function unpublishedCatalogEntries(): Promise<string[]> {
  const temporaryRoot = await mkdtemp(join(tmpdir(), "codebot-production-catalog-check-"));
  try {
    const artifactRoot = join(temporaryRoot, "artifacts");
    await buildProductionCatalog(artifactRoot);
    const publication = await readPublication(artifactRoot);
    const listings: CatalogListing[] = [
      ...publication.skills.map((skill) => ({
        label: `skill ${skill.slug}`,
        path: `/v1/skills/${encodeURIComponent(skill.id)}`,
        version: skill.version,
      })),
      ...publication.agents.map((agent) => ({
        label: `agent ${agent.id.replace("codebot-curated-agent-", "")}`,
        path: `/v1/marketplace/agents/${encodeURIComponent(agent.id)}`,
        version: agent.version,
      })),
    ];
    const [live, retired] = await Promise.all([
      Promise.all(listings.map(async (listing) => ({ ...listing, liveVersion: await fetchLiveVersion(listing.path) }))),
      Promise.all(
        publication.retiredAgents.map(async (slug) => ({
          slug,
          liveVersion: await fetchLiveVersion(`/v1/marketplace/agents/codebot-curated-agent-${slug}`),
        })),
      ),
    ]);
    return [
      ...live.filter(({ liveVersion }) => liveVersion === null).map(({ label }) => `${label} (missing)`),
      ...retired
        .filter(({ liveVersion }) => liveVersion !== null)
        .map(({ slug }) => `retired agent ${slug} (still listed)`),
      ...live
        .filter(({ liveVersion, version }) => liveVersion !== null && liveVersion < version)
        .map(({ label }) => label),
    ];
  } finally {
    await rm(temporaryRoot, { recursive: true, force: true });
  }
}

async function fetchLiveVersion(path: string): Promise<number | null> {
  const response = await fetch(new URL(path, productionApiUrl));
  if (response.status === 404) return null;
  if (!response.ok) throw new Error(`The live Marketplace answered ${path} with HTTP ${response.status}.`);
  const value = await response.json();
  if (!isDynamicRecord(value) || !isNumber(value.version)) {
    throw new Error(`The live Marketplace sent an invalid listing for ${path}.`);
  }
  return value.version;
}

async function verifyProductionAdmin(token: string): Promise<void> {
  const response = await fetch(new URL("/v1/skills/admin/submissions", productionApiUrl), {
    headers: { authorization: `Bearer ${token}` },
  });
  if (!response.ok) {
    throw new Error(`Production admin verification failed with HTTP ${response.status}.`);
  }
}

async function run(command: string, args: string[]): Promise<void> {
  await new Promise<void>((resolvePromise, reject) => {
    const child = spawn(command, args, { cwd: authApiRoot, stdio: "inherit" });
    child.once("error", reject);
    child.once("exit", (code, signal) => {
      if (code === 0) resolvePromise();
      else
        reject(
          new Error(`${command} failed${signal ? ` with signal ${signal}` : ` with exit code ${code ?? "unknown"}`}.`),
        );
    });
  });
}

export function parsePublicationArguments(args: string[]): { apply: boolean; target: "local" | "production" } {
  if (args.length === 0) return { apply: false, target: "production" };
  if (args.length === 1 && args[0] === "--local") return { apply: false, target: "local" };
  if (args.length === 2 && args.includes("--local") && args.includes("--apply"))
    return { apply: true, target: "local" };
  if (args.length === 2 && args.includes("--apply") && args.includes("--confirm-production"))
    return { apply: true, target: "production" };
  throw new Error("Use --local --apply for dev, or both --apply and --confirm-production for production.");
}

if (import.meta.main) {
  if (process.argv.includes("--help")) {
    process.stdout.write(
      "Usage: bun run marketplace:publish:production -- [--local] [--apply] [--confirm-production]\nLocal seed: bun run marketplace:seed:local\nProduction requires --apply --confirm-production and SKILLS_ADMIN_TOKEN. No flags performs an offline dry run.\n",
    );
    process.exit(0);
  }
  const options = parsePublicationArguments(process.argv.slice(2));
  publishProductionCatalog(options.apply, options.target).catch((error) => {
    logger.error("Production catalog publication failed.", toLogValue(error));
    process.exitCode = 1;
  });
}
