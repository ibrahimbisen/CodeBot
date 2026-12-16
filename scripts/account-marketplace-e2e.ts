// The Marketplace of the Bun account service: the seed of the built CodeBot catalog at start and by command, the
// lists and filters of Skills and Agents, details, icons, downloads with sign-in, install receipts, skill publishing (checks, owner rules,
// unpublish), the routes that stay off (agent publishing, admin), and the rate limit of install receipts.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cp, mkdir } from "node:fs/promises";
import { join } from "node:path";
import {
  decodeMarketplaceAgentDetail,
  decodeMarketplaceAgentPage,
  decodeMarketplaceSkillDetail,
  decodeMarketplaceSkillPage,
} from "@codebot/contracts/ipc";
import { type DynamicRecord, isDynamicRecord, isNumber, isString } from "@codebot/contracts/runtime-values";
import { zipSync } from "fflate";
import {
  type AccountService,
  api,
  Checks,
  closeAll,
  errorCode,
  freePort,
  ROOT,
  removeFolder,
  startAccountService,
  temporaryFolder,
  textField,
} from "./account-e2e-support";
import { buildProductionCatalog } from "./build-production-catalog";

const checks = new Checks();
const services: AccountService[] = [];
const SEED_ENTRY = join(ROOT, "apps", "auth-api", "src", "bun", "marketplace-seed.ts");
const EXPECTED_SKILLS = 41;
const EXPECTED_AGENTS = 29;

function records(value: unknown, key: string): DynamicRecord[] {
  if (!isDynamicRecord(value)) return [];
  const list = value[key];
  return Array.isArray(list) ? list.filter(isDynamicRecord) : [];
}

async function listAll(origin: string, path: string, key: string, query = ""): Promise<DynamicRecord[]> {
  const items: DynamicRecord[] = [];
  let cursor: string | null = null;
  for (let page = 0; page < 20; page += 1) {
    const params = new URLSearchParams(query);
    params.set("limit", "20");
    if (cursor) params.set("cursor", cursor);
    const answer = await api(origin, `${path}?${params.toString()}`);
    if (answer.status !== 200) throw new Error(`${path} answered ${answer.status}: ${JSON.stringify(answer.body)}`);
    items.push(...records(answer.body, key));
    const next = isDynamicRecord(answer.body) ? answer.body.nextCursor : null;
    if (!isString(next)) return items;
    cursor = next;
  }
  throw new Error(`${path} has too many pages.`);
}

async function download(origin: string, path: string, token?: string): Promise<{ status: number; bytes: Uint8Array }> {
  const response = await fetch(`${origin}${path}`, { headers: token ? { Authorization: `Bearer ${token}` } : {} });
  return { status: response.status, bytes: new Uint8Array(await response.arrayBuffer()) };
}

async function run(): Promise<void> {
  const work = await temporaryFolder("codebot-marketplace-e2e");
  try {
    const catalog = join(work, "catalog");
    await buildProductionCatalog(catalog);
    const dataDir = join(work, "data");
    await mkdir(dataDir, { recursive: true });
    await cp(catalog, join(dataDir, "marketplace-catalog"), { recursive: true });

    const port = await freePort();
    let service = await startAccountService({ port, provider: null, clientId: "", clientSecret: "", dataDir });
    services.push(service);
    checks.add(
      "start: the service seeds the catalog of its data folder",
      service.logs.some((line) => line.includes("The Marketplace catalog was seeded.")),
      service.logs.filter((line) => line.includes("Marketplace")),
    );

    const skills = await listAll(service.origin, "/v1/skills/", "skills");
    const agents = await listAll(service.origin, "/v1/marketplace/agents/", "agents");
    checks.add(`skills: ${EXPECTED_SKILLS} are listed`, skills.length === EXPECTED_SKILLS, skills.length);
    checks.add(`agents: ${EXPECTED_AGENTS} are listed`, agents.length === EXPECTED_AGENTS, agents.length);
    checks.add(
      "lists: every entry is by CodeBot and verified",
      [...skills, ...agents].every((entry) => entry.creatorName === "CodeBot" && entry.verified === true),
    );
    const verifiedSkills = await listAll(service.origin, "/v1/skills/", "skills", "verified=true");
    const publicSkills = await listAll(service.origin, "/v1/skills/", "skills", "verified=false");
    const verifiedAgents = await listAll(service.origin, "/v1/marketplace/agents/", "agents", "verified=true");
    const publicAgents = await listAll(service.origin, "/v1/marketplace/agents/", "agents", "verified=false");
    checks.add(
      "filters: Verified has all entries and Public none",
      verifiedSkills.length === EXPECTED_SKILLS &&
        publicSkills.length === 0 &&
        verifiedAgents.length === EXPECTED_AGENTS &&
        publicAgents.length === 0,
    );
    const featuredSkills = await listAll(service.origin, "/v1/skills/", "skills", "featured=true");
    const featuredAgents = await listAll(service.origin, "/v1/marketplace/agents/", "agents", "featured=true");
    checks.add(
      "filters: four featured Skills and four featured Agents",
      featuredSkills.length === 4 && featuredAgents.length === 4,
      { skills: featuredSkills.length, agents: featuredAgents.length },
    );
    const searched = await listAll(service.origin, "/v1/skills/", "skills", "query=review");
    const searchedAgents = await listAll(service.origin, "/v1/marketplace/agents/", "agents", "query=Research");
    checks.add(
      "search: Skills and Agents match a query",
      searched.some((skill) => skill.slug === "change-review") &&
        searchedAgents.some((agent) => agent.name === "Research Desk"),
      { skills: searched.map((skill) => skill.slug), agents: searchedAgents.map((agent) => agent.name) },
    );
    const coding = await listAll(service.origin, "/v1/skills/", "skills", "category=coding&sort=installs");
    checks.add(
      "filters: a category and a sort order",
      coding.length > 0 && coding.every((skill) => skill.category === "coding"),
    );
    const decodes = (decode: (value: unknown) => unknown, value: unknown): boolean => {
      try {
        decode(value);
        return true;
      } catch {
        return false;
      }
    };
    const skillPage = await api(service.origin, "/v1/skills/?limit=50");
    const agentPage = await api(service.origin, "/v1/marketplace/agents/?limit=50");
    const skillDetails = await Promise.all(
      skills.map((entry) => api(service.origin, `/v1/skills/${textField(entry, "id")}`)),
    );
    const agentDetails = await Promise.all(
      agents.map((entry) => api(service.origin, `/v1/marketplace/agents/${textField(entry, "id")}`)),
    );
    checks.add(
      "contract: every page and detail decodes with the decoders of the app",
      decodes(decodeMarketplaceSkillPage, skillPage.body) &&
        decodes(decodeMarketplaceAgentPage, agentPage.body) &&
        skillDetails.every((answer) => answer.status === 200 && decodes(decodeMarketplaceSkillDetail, answer.body)) &&
        agentDetails.every((answer) => answer.status === 200 && decodes(decodeMarketplaceAgentDetail, answer.body)),
    );
    const bad = await api(service.origin, "/v1/skills/?category=nope");
    checks.add("filters: an unknown category is refused", bad.status === 400 && errorCode(bad) === "invalid_category");

    const skill = skills.find((entry) => entry.slug === "change-review");
    const skillId = textField(skill, "id");
    const detail = await api(service.origin, `/v1/skills/${skillId}`);
    const bySlug = await api(service.origin, "/v1/skills/slug/change-review");
    checks.add(
      "skill: the detail and the slug lookup",
      detail.status === 200 && bySlug.status === 200 && textField(bySlug.body, "id") === skillId,
      { detail: detail.status, slug: bySlug.status },
    );
    const iconUrl = textField(detail.body, "iconUrl");
    const icon = iconUrl ? await fetch(`${service.origin}${iconUrl}`) : null;
    checks.add(
      "skill: the icon is an SVG",
      icon?.status === 200 && (icon.headers.get("Content-Type") ?? "").includes("svg"),
      { iconUrl, status: icon?.status },
    );
    await icon?.arrayBuffer();
    const anonymous = await download(service.origin, `/v1/skills/${skillId}/content`);
    checks.add("skill: a download needs sign-in", anonymous.status === 401, anonymous.status);

    const signUp = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: "marketplace-e2e@example.com", password: "marketplace-e2e-password", name: "Market Tester" },
    });
    const token = textField(signUp.body, "sessionToken");
    checks.add("sign-up: an own account for the downloads", signUp.status === 200 && token !== "", signUp.status);
    const bundle = await download(service.origin, `/v1/skills/${skillId}/content`, token);
    const bundleSha = createHash("sha256").update(bundle.bytes).digest("hex");
    checks.add(
      "skill: the signed-in download is the built bundle",
      bundle.status === 200 && bundleSha === textField(detail.body, "bundleSha256"),
      { status: bundle.status },
    );
    const receipt = await api(service.origin, `/v1/skills/${skillId}/install`, {
      token,
      body: { receiptId: "receipt-skill-1" },
    });
    const again = await api(service.origin, `/v1/skills/${skillId}/install`, {
      token,
      body: { receiptId: "receipt-skill-1" },
    });
    const afterInstall = await api(service.origin, `/v1/skills/${skillId}`);
    checks.add(
      "skill: an install receipt counts once",
      receipt.status === 200 && again.status === 200 && afterInstall.body !== null && isDynamicRecord(afterInstall.body)
        ? afterInstall.body.installs === 1
        : false,
      { receipt: receipt.status, installs: isDynamicRecord(afterInstall.body) ? afterInstall.body.installs : null },
    );
    const unsignedReceipt = await api(service.origin, `/v1/skills/${skillId}/install`, {
      body: { receiptId: "receipt-skill-2" },
    });
    checks.add("skill: an install receipt needs sign-in", unsignedReceipt.status === 401, unsignedReceipt.status);

    const agent = agents.find((entry) => entry.name === "Research Desk");
    const agentId = textField(agent, "id");
    const agentDetail = await api(service.origin, `/v1/marketplace/agents/${agentId}`);
    const listing = await api(service.origin, `/v1/marketplace/agents/${agentId}/listing`);
    checks.add("agent: the detail and the listing", agentDetail.status === 200 && listing.status === 200, {
      detail: agentDetail.status,
      listing: listing.status,
    });
    const agentSkills = records(agentDetail.body, "skills");
    let versionsOk = agentSkills.length > 0;
    for (const entry of agentSkills) {
      const id = textField(entry, "skillId") || textField(entry, "id");
      const versionId = textField(entry, "versionId");
      const version = await api(service.origin, `/v1/skills/${id}/versions/${versionId}`, { token });
      const content = await download(service.origin, `/v1/skills/${id}/versions/${versionId}/content`, token);
      const expected = isDynamicRecord(version.body) ? version.body.bundleSha256 : null;
      const actual = createHash("sha256").update(content.bytes).digest("hex");
      if (version.status !== 200 || content.status !== 200 || expected !== actual) versionsOk = false;
    }
    checks.add("agent: each skill version of the agent downloads", versionsOk, agentSkills);
    const agentReceipt = await api(service.origin, `/v1/marketplace/agents/${agentId}/install`, {
      token,
      body: { receiptId: "receipt-agent-1" },
    });
    checks.add("agent: an install receipt", agentReceipt.status === 200, agentReceipt.body);
    const mine = await api(service.origin, "/v1/skills/mine", { token });
    const mineAgents = await api(service.origin, "/v1/marketplace/agents/mine", { token });
    checks.add("mine: the own lists answer", mine.status === 200 && mineAgents.status === 200, {
      skills: mine.status,
      agents: mineAgents.status,
    });

    const submitAgent = await api(service.origin, "/v1/marketplace/agents/", { token, body: {} });
    const admin = await api(service.origin, "/v1/skills/admin/submissions", { token });
    checks.add(
      "publishing: agent submissions and admin routes stay off",
      submitAgent.status === 405 && admin.status === 404,
      { agent: submitAgent.status, admin: admin.status },
    );

    const text = (value: string) => new TextEncoder().encode(value);
    const zipOf = (files: Record<string, Uint8Array>) => zipSync(files);
    const send = async (archive: Uint8Array, who: string | null, extra: Record<string, string> = {}) => {
      const form = new FormData();
      form.set("bundle", new File([archive.slice()], "skill.zip", { type: "application/zip" }));
      form.set("category", "coding");
      for (const [key, value] of Object.entries(extra)) form.set(key, value);
      const response = await fetch(`${service.origin}/v1/skills/`, {
        method: "POST",
        headers: who ? { Authorization: `Bearer ${who}` } : {},
        body: form,
      });
      return { status: response.status, headers: response.headers, body: await response.json().catch(() => null) };
    };
    const skillMd = (name: string) => text(`---\nname: ${name}\ndescription: A test skill.\n---\nDo the thing.\n`);
    const second = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email: "marketplace-e2e-2@example.com", password: "marketplace-e2e-password", name: "Other User" },
    });
    const otherToken = textField(second.body, "sessionToken");
    const publishName = "Community Test Skill";
    // The upload limit is 5 each minute for each user: the refused uploads use 2 accounts.
    const unsigned = await send(zipOf({ "SKILL.md": skillMd(publishName) }), null);
    checks.add("publish: needs sign-in", unsigned.status === 401, unsigned.status);
    const elf = await send(
      zipOf({ "SKILL.md": skillMd("Elf Skill"), "run.sh": new Uint8Array([0x7f, 0x45, 0x4c, 0x46, 0, 0]) }),
      token,
    );
    const exe = await send(zipOf({ "SKILL.md": skillMd("Exe Skill"), "tool.exe": text("hello") }), token);
    const nul = await send(zipOf({ "SKILL.md": skillMd("Nul Skill"), "data.txt": new Uint8Array([65, 0, 66]) }), token);
    const noSkill = await send(zipOf({ "readme.md": text("x") }), otherToken);
    const badName = await send(zipOf({ "SKILL.md": skillMd("<script>") }), otherToken);
    checks.add(
      "publish: executables, unknown files, bad names and a missing SKILL.md are refused",
      [elf, exe, nul, noSkill, badName].every((answer) => answer.status === 400),
      [elf, exe, nul, noSkill, badName].map((answer) => `${answer.status} ${errorCode(answer)}`),
    );
    const big = await send(new Uint8Array(11 * 1024 * 1024), otherToken);
    checks.add("publish: a bundle over 10 MB is refused", big.status === 413 || big.status === 400, big.status);
    const published = await send(zipOf({ "SKILL.md": skillMd(publishName), "notes/extra.md": text("more") }), token, {
      showCreatorAvatar: "false",
    });
    const publishedId = textField(published.body, "skillId");
    checks.add(
      "publish: a valid skill is accepted and listed at once",
      published.status === 201 && publishedId !== "",
      published,
    );
    const community = await listAll(service.origin, "/v1/skills/", "skills", "verified=false");
    const mineEntry = community.find((entry) => entry.id === publishedId);
    checks.add(
      "publish: it shows the author and is community, not verified",
      mineEntry?.verified === false && mineEntry.creatorName === "Market Tester",
      mineEntry,
    );
    const foreignPatch = await api(service.origin, `/v1/skills/${publishedId}`, {
      method: "PATCH",
      token: otherToken,
      body: { showCreatorAvatar: true },
    });
    const foreignDelete = await api(service.origin, `/v1/skills/${publishedId}`, {
      method: "DELETE",
      token: otherToken,
    });
    const foreignUpdate = await send(zipOf({ "SKILL.md": skillMd(publishName) }), otherToken, { skillId: publishedId });
    const catalogDelete = await api(service.origin, `/v1/skills/${skillId}`, { method: "DELETE", token });
    const anonymousDelete = await api(service.origin, `/v1/skills/${publishedId}`, { method: "DELETE" });
    checks.add(
      "owner: another user cannot change or remove it, and the catalog skills are not removable",
      foreignPatch.status === 404 &&
        foreignDelete.status === 404 &&
        foreignUpdate.status === 404 &&
        catalogDelete.status === 404 &&
        anonymousDelete.status === 401,
      [foreignPatch.status, foreignDelete.status, foreignUpdate.status, catalogDelete.status, anonymousDelete.status],
    );
    const ownerUpdate = await send(zipOf({ "SKILL.md": skillMd(publishName), "v2.md": text("v2") }), token, {
      skillId: publishedId,
    });
    checks.add("owner: the owner publishes a new version", ownerUpdate.status === 201, ownerUpdate.status);
    const removed = await api(service.origin, `/v1/skills/${publishedId}`, { method: "DELETE", token });
    const gone = await api(service.origin, `/v1/skills/${publishedId}`);
    checks.add("owner: the owner unpublishes it", removed.status === 200 && gone.status === 404, [
      removed.status,
      gone.status,
    ]);

    let limited = 0;
    for (let index = 0; index < 32; index += 1) {
      const answer = await api(service.origin, `/v1/skills/${skillId}/install`, {
        token,
        body: { receiptId: `receipt-limit-${index}` },
      });
      if (answer.status === 429) limited += 1;
    }
    checks.add("rate limit: install receipts are limited each minute", limited > 0, limited);

    const command = spawnSync(process.execPath, ["--no-env-file", SEED_ENTRY], {
      env: { ...process.env, ACCOUNT_DATA_DIR: dataDir },
      encoding: "utf8",
    });
    checks.add(
      "command: a second seed with the same catalog changes nothing",
      command.status === 0 && command.stdout.includes("is already seeded"),
      { status: command.status, stdout: command.stdout, stderr: command.stderr },
    );
    const forced = spawnSync(process.execPath, ["--no-env-file", SEED_ENTRY, "--force", catalog], {
      env: { ...process.env, ACCOUNT_DATA_DIR: dataDir },
      encoding: "utf8",
    });
    const afterForce = await api(service.origin, `/v1/skills/${skillId}`);
    checks.add(
      "command: a forced seed while the service runs keeps install counts",
      forced.status === 0 &&
        forced.stdout.includes("Seeded catalog") &&
        isDynamicRecord(afterForce.body) &&
        isNumber(afterForce.body.installs) &&
        afterForce.body.installs >= 1,
      { status: forced.status, stdout: forced.stdout, stderr: forced.stderr },
    );

    await service.stop();
    services.pop();
    service = await startAccountService({
      port,
      provider: null,
      clientId: "",
      clientSecret: "",
      dataDir,
      keys: service.keys,
    });
    services.push(service);
    const restartedSkills = await listAll(service.origin, "/v1/skills/", "skills");
    checks.add(
      "restart: the catalog is current and nothing is duplicated",
      service.logs.some((line) => line.includes("The Marketplace catalog is current.")) &&
        restartedSkills.length === EXPECTED_SKILLS,
      restartedSkills.length,
    );
    const health = await api(service.origin, "/health/ready");
    checks.add("health: ready", health.status === 200, health.status);
  } finally {
    await closeAll({ services });
    await removeFolder(work);
  }
}

await checks.scenario("marketplace", run);
const passed = await checks.writeReport("account-marketplace-e2e");
process.exit(passed ? 0 : 1);
