// @vitest-environment node
// Recorded fixtures of the skill app channels for the Rust port (crates/app-catalog, `skills`).
//
// The scenario runs the real `skillIpcHandlers` (through the trusted IPC layer, as Electron registers them) on the real
// `SkillMarketplaceService`, `LocalSkillLibrary` and `githubSkillSource` (all with their Rust routes off) in a
// temporary folder, with a fake account service (the answers of `responses`), fake agents, a fake open dialog and a
// fake `fetch` for GitHub (the answers of `github`; no request leaves the process). The Rust replay
// (`cargo test -p codebot-app-catalog --test skills_parity`) serves `github` from a local HTTP server and must give the
// same results, errors with their references, requests, agent calls and files.
//
// Normalized on both sides: the folder (`<root>`), each UUID (`<uuid-N>` in the order of its first appearance; a later
// payload names it so), `receiptId` (`<receipt>`), and of local and GitHub skills `updatedAt` of a library revision
// (`<mtime>`) and `bundleSha256` (`<sha>`: the zip of a folder holds file times).
//
// This test re-runs the scenario and checks it against the fixture file.
// Regenerate the fixture: SKILLS_WRITE_FIXTURES=1 bunx vitest run src/main/rust-bridge/app-catalog-skills.test.ts
import { createHash } from "node:crypto";
import {
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type AgentSummary, IPC_ENDPOINTS } from "@codebot/contracts/ipc";
import { translateFor } from "@codebot/i18n";
import { Effect } from "effect";
import { zipSync } from "fflate";
import { describe, expect, it, vi } from "vitest";
import { runCauseEffect } from "../../backend/effect-boundary";
import { CentralAuthOperationError } from "../central-auth-effects";
import { githubSkillSource } from "../github-skill-source";
import { skillIpcHandlers } from "../ipc/skill-handlers";
import { LocalSkillLibrary } from "../local-skill-library";
import { SkillMarketplaceService } from "../skill-marketplace-service";

const { registrations, dialogAnswers, log } = vi.hoisted(() => {
  const dialogAnswers: unknown[] = [];
  const log: unknown[] = [];
  return { registrations: new Map<string, (event: unknown, payload?: unknown) => unknown>(), dialogAnswers, log };
});

vi.mock("electron", () => ({
  ipcMain: {
    handle(channel: string, listener: (event: unknown, payload?: unknown) => unknown) {
      registrations.set(channel, listener);
    },
  },
  dialog: {
    async showOpenDialog(...args: unknown[]) {
      log.push(["dialog", args.at(-1)]);
      return dialogAnswers.shift() ?? { canceled: true, filePaths: [] };
    },
  },
}));

const fixtureDir = resolve(dirname(fileURLToPath(import.meta.url)), "../../../crates/app-catalog/tests/fixtures");
const fixtureFile = join(fixtureDir, "skills.json");
const MAIN_FRAME = { url: "codebot-app://app/index.html" };
const API = "https://api.example.test";
const NOW = "2026-11-01T09:00:00.000Z";
const ZIP_TIME = new Date("2026-01-01T00:00:00.000Z");

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

const text = (value: string) => new TextEncoder().encode(value);
const base64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
const markdown = (name: string, description: string, body: string) =>
  `---\nname: ${name}\ndescription: ${description}\n---\n${body}\n`;
const zip = (files: Record<string, string>) =>
  zipSync(Object.fromEntries(Object.entries(files).map(([name, value]) => [name, text(value)])), { mtime: ZIP_TIME });

const bundles = {
  catalogTwo: zip({
    "SKILL.md": markdown("Catalog One", "The first catalog skill.", "Version two."),
    "notes/readme.txt": "Read me.",
  }),
  catalogOne: zip({ "SKILL.md": markdown("Catalog One", "The first catalog skill.", "Version one.") }),
  own: zip({ "SKILL.md": markdown("Own", "Somebody else's own skill.", "Other body.") }),
  pack: zip({
    "SKILL.md": markdown("Pack", "A pack of skills.", "Pack body."),
    "skills/pack-extra/SKILL.md": markdown("Pack Extra", "The extra skill of the pack.", "Extra body."),
  }),
};

const summary = (id: string, extra: { [key: string]: Json | undefined } = {}) => ({
  id,
  slug: "catalog-one",
  name: "Catalog One",
  description: "The first catalog skill.",
  category: "coding",
  creatorName: "Maker",
  creatorAvatarUrl: "/media/c.png",
  version: 2,
  installs: 4,
  featured: false,
  verified: true,
  iconUrl: "/media/i.png",
  updatedAt: NOW,
  ...extra,
});
const detail = (id: string, bundle: Uint8Array, extra: { [key: string]: Json | undefined } = {}) => ({
  ...summary(id),
  versionId: `${id}-v2`,
  bundleSha256: sha256(bundle),
  instructions: "Version two.",
  files: ["SKILL.md"],
  ...extra,
});
const submission = (extra: { [key: string]: Json | undefined } = {}) => ({
  id: "sub-1",
  showCreatorAvatar: true,
  skillId: "cat-1",
  slug: "my-skill",
  name: "My Skill",
  description: "My own skill.",
  category: "design",
  version: 1,
  status: "pending",
  rejectionNote: null,
  iconUrl: "/media/s.png",
  createdAt: NOW,
  ...extra,
});

const responses: Record<string, { json?: unknown; fail?: string; bytes?: string }> = {
  "GET /v1/skills/?": {
    json: {
      skills: [
        { ...summary("cat-1"), verified: undefined, extra: 1, verifiedLater: true },
        summary("cat-2", { iconUrl: null, creatorAvatarUrl: undefined, verified: false, name: "Another" }),
      ],
      nextCursor: "next",
    },
  },
  "GET /v1/skills/?query=x&category=coding&verified=false&sort=name&limit=5": {
    json: { skills: [], nextCursor: null },
  },
  "GET /v1/skills/?category=research": { json: { skills: [{ id: 1 }], nextCursor: null } },
  "GET /v1/skills/cat-1": { json: detail("cat-1", bundles.catalogTwo) },
  "GET /v1/skills/cat-bad": { json: detail("cat-bad", bundles.catalogTwo, { bundleSha256: "0".repeat(64) }) },
  "GET /v1/skills/cat-own": {
    json: detail("cat-own", bundles.own, { slug: "own", name: "Own", description: "Somebody else's own skill." }),
  },
  "GET /v1/skills/cat-pack": {
    json: detail("cat-pack", bundles.pack, { slug: "pack", name: "Pack", description: "A pack of skills." }),
  },
  "GET /v1/skills/a%2Fb": { fail: "Skill not found." },
  "GET /v1/skills/slug/catalog-one": { json: detail("cat-1", bundles.catalogTwo, { iconUrl: null }) },
  "GET /v1/skills/mine": { json: [submission(), submission({ id: "sub-2", iconUrl: null, status: "approved" })] },
  "POST /v1/skills/": { json: submission() },
  "GET /v1/skills/cat-1/content": { bytes: base64(bundles.catalogTwo) },
  "GET /v1/skills/cat-bad/content": { bytes: base64(bundles.catalogTwo) },
  "GET /v1/skills/cat-own/content": { bytes: base64(bundles.own) },
  "GET /v1/skills/cat-pack/content": { bytes: base64(bundles.pack) },
  "POST /v1/skills/cat-1/install": { json: { installed: true } },
  "POST /v1/skills/cat-pack/install": { fail: "Receipt refused." },
  "GET /v1/skills/cat-1/versions/v1": {
    json: detail("cat-1", bundles.catalogOne, { version: 1, versionId: "v1", instructions: "Version one." }),
  },
  "GET /v1/skills/cat-1/versions/v1/content": { bytes: base64(bundles.catalogOne) },
};

const GITHUB_API = "https://api.github.com";
const GITHUB_RAW = "https://raw.githubusercontent.com";
const COMMIT = "a".repeat(40);
const ALPHA = markdown("Alpha", "The alpha skill.", "Alpha body.");
const BETA = markdown("Beta", "The beta skill.", "Beta body.");
type GithubAnswer = { status: number; headers?: Record<string, string>; json?: unknown; text?: string };
const github: Record<string, GithubAnswer> = {
  [`${GITHUB_API}/repos/octo/skills/commits/HEAD`]: {
    status: 200,
    json: { sha: COMMIT, commit: { committer: { date: "2026-10-01T00:00:00Z" } } },
  },
  [`${GITHUB_API}/repos/octo/skills/git/trees/${COMMIT}?recursive=1`]: {
    status: 200,
    json: {
      truncated: false,
      tree: [
        { path: "README.md", type: "blob", size: 5, mode: "100644" },
        { path: "skills", type: "tree" },
        { path: "skills/alpha/SKILL.md", type: "blob", size: ALPHA.length, mode: "100644" },
        { path: "skills/alpha/run.sh", type: "blob", size: 10, mode: "100755" },
        { path: "skills/beta/SKILL.md", type: "blob", size: BETA.length, mode: "100644" },
      ],
    },
  },
  [`${GITHUB_RAW}/octo/skills/${COMMIT}/skills/alpha/SKILL.md`]: { status: 200, text: ALPHA },
  [`${GITHUB_RAW}/octo/skills/${COMMIT}/skills/alpha/run.sh`]: { status: 200, text: "echo alpha" },
  [`${GITHUB_RAW}/octo/skills/${COMMIT}/skills/beta/SKILL.md`]: { status: 200, text: BETA },
  [`${GITHUB_API}/repos/octo/missing/commits/HEAD`]: { status: 404, json: { message: "Not Found" } },
  [`${GITHUB_API}/repos/octo/limited/commits/HEAD`]: {
    status: 403,
    headers: { "x-ratelimit-remaining": "0" },
    json: { message: "rate limited" },
  },
  [`${GITHUB_API}/repos/octo/skills/commits/main`]: {
    status: 200,
    json: { sha: COMMIT, commit: { committer: { date: "2026-10-01T00:00:00Z" } } },
  },
};

/** The files of the folder before the scenario (`base64:` marks bytes). */
const setup: Record<string, string> = {
  "workspaces/a1/drafts/my-skill/SKILL.md": markdown("My Skill", "My own skill.", "First body."),
  "workspaces/a1/drafts/my-skill/notes.md": "Some notes.",
  "workspaces/a1/.agents/skills/folder-skill/SKILL.md": markdown("Folder Skill", "A skill in a folder.", "Body."),
  "workspaces/a1/.claude/skills/own/SKILL.md": markdown("Own", "My own skill in a folder.", "Own body."),
  "workspaces/a2/.keep": "",
  "workspaces/a3/.keep": "",
  "packages/pkg-folder/SKILL.md": markdown("Folder Package", "A package in a folder.", "Package body."),
  "packages/pkg.zip": `base64:${base64(zip({ "SKILL.md": markdown("Zip Package", "A zipped package.", "Zip body.") }))}`,
  "packages/bad.zip": "not a zip",
};

const agents = (root: string) => [
  { id: "a1", name: "One", provider: "codex", workspacePath: join(root, "workspaces", "a1") },
  { id: "a2", name: "Two", provider: "claude", workspacePath: join(root, "workspaces", "a2") },
  { id: "a3", name: "Three", provider: "codex", workspacePath: join(root, "workspaces", "a3") },
];

function formFields(form: FormData): unknown[] {
  const out: unknown[] = [];
  for (const [name, value] of form.entries()) {
    if (typeof value === "string") out.push([name, value]);
    else {
      // A `File` (Node types it apart from the DOM `File`).
      const file: { type: string; name: string; size: number } = value;
      out.push([name, { type: file.type, fileName: file.name, size: file.size }]);
    }
  }
  return out;
}

const auth = {
  requestAuthorized<T>(path: string, init: RequestInit, decoder: (value: unknown) => T, timeoutMs?: number) {
    const method = init.method ?? "GET";
    const body =
      init.body instanceof FormData
        ? { form: formFields(init.body) }
        : typeof init.body === "string"
          ? { json: JSON.parse(init.body) }
          : null;
    log.push(["request", method, path, body, timeoutMs ?? null]);
    const answer = responses[`${method} ${path}`];
    if (!answer || answer.fail !== undefined)
      return Effect.fail(
        new CentralAuthOperationError({ cause: new Error(answer?.fail ?? `Unexpected ${method} ${path}`) }),
      );
    try {
      return Effect.succeed(decoder(JSON.parse(JSON.stringify(answer.json))));
    } catch (error) {
      return Effect.fail(new CentralAuthOperationError({ cause: error }));
    }
  },
  downloadAuthorized(path: string) {
    log.push(["download", path]);
    const answer = responses[`GET ${path}`];
    if (!answer?.bytes)
      return Effect.fail(new CentralAuthOperationError({ cause: new Error(`Unexpected download ${path}`) }));
    return Effect.succeed(new Uint8Array(Buffer.from(answer.bytes, "base64")));
  },
  resolveApiUrl: (path: string) => new URL(path, API).href,
};

/** The GitHub hosts: the answers of `github`; the requests of a step are logged sorted (8 run at a time). */
const githubRequests: string[] = [];
async function githubFetch(url: string): Promise<Response> {
  githubRequests.push(url);
  const answer = github[url];
  if (!answer) return new Response("missing", { status: 404 });
  const body = answer.text ?? JSON.stringify(answer.json);
  return new Response(body, { status: answer.status, headers: answer.headers ?? {} });
}

/** The `{ path, content }` of a "write" step. */
function writeInput(input: unknown): { path: string; content: string } {
  if (input === null || typeof input !== "object" || !("path" in input) || !("content" in input))
    throw new Error("A write step needs a path and a content.");
  return { path: String(input.path), content: String(input.content) };
}

/** The draft of a `skills:choose-package` answer. */
function draftOf(result: Json | undefined): { draftId: string } {
  if (result === null || typeof result !== "object" || Array.isArray(result) || typeof result.draftId !== "string")
    throw new Error("The package was not staged.");
  return { draftId: result.draftId };
}

function referenceOf(error: unknown): string | null {
  const name = error instanceof Error ? error.name : "";
  return /^Error\[ref:(.+)\]$/u.exec(name)?.[1] ?? null;
}

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

/** The normalizer of one run: the folder, the UUIDs by first appearance, and the values that change each run. */
function normalizer(root: string) {
  const ids = new Map<string, string>();
  const walk = (value: Json): Json => {
    if (Array.isArray(value)) return value.map(walk);
    if (value === null || typeof value !== "object") return value;
    const out: { [key: string]: Json } = {};
    const id = typeof value.id === "string" ? value.id : typeof value.skillId === "string" ? value.skillId : "";
    const generated = id.startsWith("local-skill-") || id.startsWith("github:");
    for (const [key, item] of Object.entries(value)) {
      if (key === "receiptId") out[key] = "<receipt>";
      else if (generated && key === "bundleSha256") out[key] = "<sha>";
      else if (id.startsWith("local-skill-") && key === "updatedAt") out[key] = "<mtime>";
      else out[key] = walk(item);
    }
    return out;
  };
  return {
    ids,
    apply(value: unknown): Json {
      const plain: Json = JSON.parse(JSON.stringify(value ?? null));
      const textValue = JSON.stringify(walk(plain))
        .split(root)
        .join("<root>")
        .replace(UUID, (found) => {
          if (!ids.has(found)) ids.set(found, `<uuid-${ids.size + 1}>`);
          return ids.get(found) ?? found;
        });
      const normalized: Json = JSON.parse(textValue);
      return normalized;
    },
    /** A recorded payload with the folder and the UUIDs of this run. */
    payload(value: Json): unknown {
      let textValue = JSON.stringify(value).split("<root>").join(root);
      for (const [found, placeholder] of ids) textValue = textValue.split(placeholder).join(found);
      // `{ $bytes: base64 }` is a `Uint8Array` (the encoding of the Tauri shim).
      return JSON.parse(textValue, (_key, item) =>
        item !== null && typeof item === "object" && typeof item.$bytes === "string"
          ? new Uint8Array(Buffer.from(item.$bytes, "base64"))
          : item,
      );
    },
  };
}

/** The files under the folder (`local-skills` and `workspaces`): text, parsed JSON, or `<zip>`. */
function files(root: string, normalize: ReturnType<typeof normalizer>): Json {
  const out: { [key: string]: Json } = {};
  const visit = (path: string) => {
    for (const name of readdirSync(path)) {
      const full = join(path, name);
      if (statSync(full).isDirectory()) visit(full);
      else {
        const key = relative(root, full).replaceAll("\\", "/");
        const content = readFileSync(full);
        const mode = statSync(full).mode & 0o111 ? " (x)" : "";
        out[`${key}${mode}`] = full.endsWith(".zip")
          ? "<zip>"
          : full.endsWith(".json")
            ? JSON.parse(content.toString("utf8"))
            : content.toString("utf8");
      }
    }
  };
  for (const top of ["local-skills", "workspaces"]) {
    try {
      visit(join(root, top));
    } catch {}
  }
  const normalized = normalize.apply(out);
  if (normalized === null || typeof normalized !== "object" || Array.isArray(normalized)) return normalized;
  return Object.fromEntries(
    Object.keys(normalized)
      .sort()
      .map((key) => [key, normalized[key] ?? null]),
  );
}

type Run = (channel: string, payload?: Json) => Promise<{ result?: Json | undefined }>;

async function record(script: (run: Run, root: string) => Promise<void>) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "skills-fixture-")));
  registrations.clear();
  dialogAnswers.length = 0;
  for (const [path, content] of Object.entries(setup)) {
    const full = join(root, path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, content.startsWith("base64:") ? Buffer.from(content.slice(7), "base64") : content);
  }
  // The service reads only these fields of `AgentSummary`.
  const list: AgentSummary[] = JSON.parse(JSON.stringify(agents(root)));
  const notRust = async () => undefined;
  const skills = new SkillMarketplaceService(
    auth,
    () => list,
    (agentId) =>
      Effect.sync(() => {
        log.push(["refreshAgentRuntime", agentId]);
      }).pipe(Effect.ensuring(Effect.sync(() => log.push(["skillsChanged", agentId])))),
    new LocalSkillLibrary(join(root, "local-skills"), () => list, notRust),
    githubSkillSource((url) => githubFetch(String(url))),
    notRust,
  );
  const { skills: group } = skillIpcHandlers({
    skills,
    getMainWindow: () => null,
    translate: translateFor("en"),
  });
  const channels = new Map(Object.entries(IPC_ENDPOINTS.skills).map(([key, endpoint]) => [key, endpoint.channel]));
  for (const [key, bind] of Object.entries(group)) bind(channels.get(key) ?? key);
  const normalize = normalizer(root);
  const steps: unknown[] = [];
  const run: Run = async (channel, payload = null) => {
    log.length = 0;
    githubRequests.length = 0;
    const input = payload === null ? undefined : normalize.payload(payload);
    let outcome: { result: Json | undefined } | { error: string; reference: Json };
    try {
      let result: unknown;
      if (channel === "write") {
        const { path, content } = writeInput(input);
        writeFileSync(path, content);
      } else if (channel === "dialog") {
        dialogAnswers.push(input);
      } else if (channel.startsWith("service:")) {
        const items = (Array.isArray(input) ? input : [input]).map((item) => String(item ?? ""));
        const [agentId = "", value = "", versionId = ""] = items;
        const call = {
          "service:readGithub": () => skills.readGithub(agentId),
          "service:listPublishable": () => skills.listPublishable(agentId),
          "service:listTemplateSkills": () => skills.listTemplateSkills(agentId),
          "service:installVersion": () => skills.installVersion({ agentId, skillId: value, versionId }),
          "service:libraryWithdraw": () => skills.requireLocalLibrary().withdraw(agentId, Number(value)),
        }[channel];
        if (!call) throw new Error(`No service call ${channel}.`);
        const effect: Effect.Effect<unknown, { readonly cause: unknown }> = call();
        result = await runCauseEffect(effect);
      } else {
        const listener = registrations.get(channel);
        if (!listener) throw new Error(`No listener on ${channel}.`);
        result = await listener({ senderFrame: MAIN_FRAME, sender: { id: 1 } }, input);
      }
      const shownResult: Json = JSON.parse(JSON.stringify(result ?? null));
      outcome = { result: shownResult };
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      outcome = { error: message, reference: channel.startsWith("service:") ? null : referenceOf(error) };
    }
    const shown = [...log, ...[...githubRequests].sort().map((url) => ["github", url])];
    const step = normalize.apply({ channel, payload, ...outcome, log: shown });
    steps.push(step);
    return { result: step !== null && typeof step === "object" && !Array.isArray(step) ? step.result : undefined };
  };
  await script(run, root);
  steps.push({ channel: "files", payload: null, result: files(root, normalize), log: [] });
  rmSync(root, { recursive: true, force: true });
  return {
    format: 1,
    api: API,
    agents: normalize.apply(list),
    setup,
    responses,
    github,
    steps,
  };
}

const githubId = (path: string) => `github:octo/skills@${COMMIT}:${path}`;

async function scenario(run: Run): Promise<void> {
  // The local library: create (and install), the managed folder (saved only), errors.
  await run("skills:local-list");
  await run("skills:local-create", { agentId: "a1", sourcePath: "drafts/my-skill" });
  await run("skills:local-create", { agentId: "a1" });
  await run("skills:local-create", { agentId: "nobody", sourcePath: "drafts/my-skill" });
  await run("skills:local-create", { agentId: "a1", sourcePath: "../x" });
  await run("skills:local-create", { agentId: "a1", sourcePath: "drafts/missing" });
  await run("skills:local-create", { agentId: "a1", sourcePath: ".agents/skills/folder-skill" });
  await run("skills:local-create", { agentId: "a1", sourcePath: "drafts/my-skill" });
  await run("skills:local-list");
  await run("skills:local-get", { skillId: "local-skill-<uuid-1>" });
  await run("skills:local-get", { skillId: "local-skill-<uuid-1>", revision: 1 });
  await run("skills:local-get", { skillId: "local-skill-<uuid-1>", revision: 4 });
  await run("skills:local-get", { skillId: "nope" });
  await run("skills:local-get", { skillId: `local-skill-${"0".repeat(36)}` });
  await run("write", {
    path: "<root>/workspaces/a1/drafts/my-skill/SKILL.md",
    content: "---\nname: My Skill\ndescription: My own skill.\n---\nSecond body.\n",
  });
  await run("skills:local-revise", {
    agentId: "a1",
    skillId: "local-skill-<uuid-1>",
    expectedRevision: 1,
    sourcePath: "drafts/my-skill",
  });
  await run("skills:local-revise", {
    agentId: "a1",
    skillId: "local-skill-<uuid-1>",
    expectedRevision: 1,
    sourcePath: "drafts/my-skill",
  });
  await run("skills:local-revise", {
    agentId: "a2",
    skillId: "local-skill-<uuid-1>",
    expectedRevision: 2,
    sourcePath: "drafts/my-skill",
  });
  await run("skills:local-install", { agentId: "a2", skillId: "local-skill-<uuid-1>", revision: 1 });
  await run("skills:local-install", { agentId: "a2", skillId: "local-skill-<uuid-1>", revision: 9 });
  await run("skills:local-install", { agentId: "a2", skillId: "local-skill-<uuid-1>" });

  // The catalog.
  await run("skills:list");
  await run("skills:list", { query: "x", category: "coding", verified: false, sort: "name", limit: 5 });
  await run("skills:list", { category: "research" });
  await run("skills:list", { sort: "new" });
  await run("skills:list", []);
  await run("skills:get", "cat-1");
  await run("skills:get", "a/b");
  await run("skills:get", githubId("skills/alpha"));
  await run("skills:get", "");
  await run("skills:get", "local-skill-<uuid-1>");
  await run("skills:get-by-slug", "catalog-one");
  await run("skills:get-by-slug", 5);
  await run("skills:list-mine");

  // Packages and submissions.
  await run("skills:choose-package");
  await run("dialog", { canceled: false, filePaths: ["<root>/packages/pkg-folder"] });
  const folderDraft = draftOf((await run("skills:choose-package")).result);
  await run("dialog", { canceled: false, filePaths: ["<root>/packages/pkg.zip"] });
  const zipDraft = draftOf((await run("skills:choose-package")).result);
  await run("dialog", { canceled: false, filePaths: ["<root>/packages/bad.zip"] });
  await run("skills:choose-package");
  await run("dialog", { canceled: false, filePaths: ["<root>/packages/none.zip"] });
  await run("skills:choose-package");
  await run("dialog", { canceled: false, filePaths: [] });
  await run("skills:choose-package");
  const png = {
    $bytes: base64(
      new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, 1, 2]),
    ),
  };
  await run("skills:submit", {
    draftId: folderDraft.draftId,
    category: "design",
    showCreatorAvatar: true,
    skillId: "cat-1",
    icon: { mimeType: "image/png", bytes: png },
  });
  await run("skills:submit", { draftId: folderDraft.draftId, category: "design", icon: null });
  await run("skills:submit", { draftId: zipDraft.draftId, category: "design", icon: null, skillId: "" });
  await run("skills:submit", { draftId: zipDraft.draftId, category: "design", icon: null, showCreatorAvatar: false });
  await run("skills:submit", { draftId: "nope", category: "design", icon: null });
  await run("skills:submit", { draftId: "nope", category: "design" });
  await run("skills:submit", { draftId: "nope", category: "bad" });
  await run("skills:submit", { draftId: "nope", category: "design", icon: { mimeType: "image/gif", bytes: png } });
  await run("skills:submit", { draftId: "nope", category: "design", icon: null, showCreatorAvatar: "yes" });

  // Installs, switches and removals.
  await run("skills:install", { agentId: "a1", skillId: "cat-1" });
  await run("skills:list-installed", "a1");
  await run("skills:install", { agentId: "a1", skillId: "cat-bad" });
  await run("skills:install", { agentId: "a1", skillId: "cat-own" });
  await run("skills:install", { agentId: "a2", skillId: "cat-pack" });
  await run("skills:install", { agentId: "a3", skillId: "cat-1", versionId: "v1" });
  await run("skills:list-installed", "a3");
  await run("skills:install", { agentId: "a1", skillId: "local-skill-<uuid-1>", versionId: "x" });
  await run("skills:install", { agentId: "a1", skillId: githubId("skills/alpha") });
  await run("skills:install", { agentId: "a1", skillId: "github:nope" });
  await run("skills:install", { agentId: "zz", skillId: "cat-1" });
  await run("skills:install", { agentId: "a1" });
  await run("skills:list-installed", "a2");
  await run("skills:list-installed", "zz");
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-1", enabled: false });
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-1", enabled: false });
  await run("skills:list-installed", "a1");
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-1", enabled: true });
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-9", enabled: true });
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-1" });
  await run("write", { path: "<root>/workspaces/a1/.agents/skills/catalog-one/extra.txt", content: "mine" });
  await run("skills:set-enabled", { agentId: "a1", skillId: "cat-1", enabled: false });
  await run("skills:uninstall", { agentId: "a1", skillId: "cat-1" });
  await run("skills:install", { agentId: "a1", skillId: "cat-1" });
  await run("skills:install", { agentId: "a1", skillId: "cat-1", replaceModified: true });
  await run("write", { path: "<root>/workspaces/a1/.agents/skills/catalog-one/extra.txt", content: "mine again" });
  await run("skills:uninstall", { agentId: "a1", skillId: "cat-1", removeModified: true });
  await run("skills:uninstall", { agentId: "a1", skillId: "cat-1" });
  await run("skills:uninstall", { agentId: "a1" });

  // What the other groups call.
  await run("service:readGithub", "github.com/octo/skills");
  await run("service:readGithub", "https://github.com/octo/skills/tree/main/skills");
  await run("service:readGithub", "https://github.com/octo/missing");
  await run("service:readGithub", "https://gitlab.com/octo/skills");
  await run("service:readGithub", "github.com/octo/limited");
  await run("service:listPublishable", "a3");
  await run("service:listPublishable", "a1");
  await run("service:listPublishable", "a2");
  await run("service:listTemplateSkills", "a1");
  await run("service:listTemplateSkills", "a3");
  await run("service:listTemplateSkills", "a2");
  await run("service:installVersion", ["a2", "cat-1", "v1"]);
  await run("service:libraryWithdraw", ["local-skill-<uuid-1>", "1"]);
  await run("skills:local-list");
}

describe("skill channel fixtures", () => {
  if (process.env.SKILLS_WRITE_FIXTURES === "1") {
    it("writes the fixture", { timeout: 300_000 }, async () => {
      mkdirSync(fixtureDir, { recursive: true });
      writeFileSync(fixtureFile, `${JSON.stringify(await record(scenario), null, 1)}\n`);
    });
    return;
  }

  it("the fixture matches what the TypeScript code does now", { timeout: 300_000 }, async () => {
    const stored = JSON.parse(readFileSync(fixtureFile, "utf8"));
    expect(JSON.parse(JSON.stringify(await record(scenario)))).toEqual(stored);
  });
});
