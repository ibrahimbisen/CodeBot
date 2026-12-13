// biome-ignore-all lint/plugin: fixture replay is deliberately untyped JSON in and out; the compared outcome is the check.
// biome-ignore-all lint/suspicious/noExplicitAny: scenario params and results are untyped JSON.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test feeds JSON fixture params to typed functions; the compared outcome is the check.
// Conformance for the services crate (crates/services). Fixtures: tests/conformance/fixtures/svc-*.json.
//   - "recorded" fixtures hold what the TypeScript code returns. This test re-runs the TS code and checks them,
//     and `cargo test -p codebot-services --test conformance` replays the same files through the Rust code.
//   - "sample" fixtures cover private TS functions; their values come from reading the TS source.
// Regenerate recorded fixtures:
//   SERVICES_WRITE_FIXTURES=1 node node_modules/vitest/vitest.mjs run src/main/rust-bridge/services.test.ts
import { createHash } from "node:crypto";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  AGENT_PROVIDER_DESCRIPTORS,
  agentProviderCliName,
  agentProviderDescriptor,
} from "@codebot/contracts/agent-providers";
import { Effect, Result } from "effect";
import { zipSync } from "fflate";
import { afterEach, describe, expect, it, vi } from "vitest";
import { agentCommandForm, assertAgentArgs, assertWindowsScriptArgs } from "../../backend/acp-agent-command";
import { PasswordVaultError } from "../../backend/password-vault";
import { BitwardenConnectorService, BitwardenKeyIdBackfillError } from "../bitwarden-connector-service";
import { BitwardenConnectorStore } from "../bitwarden-connector-store";
import { createCustomAgentChanges } from "../custom-agent-changes";
import { CustomAgentStore } from "../custom-agent-store";
import { githubAppConfig } from "../github-connector-config";
import { GitHubConnectorStore } from "../github-connector-store";
import { parseCheckCustomAgent, parseDeleteCustomAgent, parseSaveCustomAgent } from "../ipc/custom-agent-inputs";
import { parseGpuStatus } from "../local-model-servers/gpu-status";
import { hostScanTargets } from "../local-model-servers/monitor";
import { parsePrometheusText } from "../local-model-servers/prometheus-text";
import { measureServerInTypeScript } from "../local-model-servers/server-measure";
import { serverCredentials } from "../local-model-servers/server-read";
import { LocalSkillLibrary } from "../local-skill-library";
import { listManagedSkillsForChat, ManagedSkillService } from "../managed-skill-service";
import { parseModelList } from "../model-server-probe";
import { OnePasswordConnectorStore } from "../onepassword-connector-store";
import { SkillLearningPreferenceStore } from "../skill-learning-preference-store";
import { readPackFolders, SkillMarketplaceService } from "../skill-marketplace-service";
import { readSkillArchive } from "../skill-package";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const fixtureDir = join(root, "tests", "conformance", "fixtures");
const FAILED = -32000;

interface ServicesFixture {
  format: 1;
  name: string;
  source: "recorded" | "sample";
  method: string;
  params: unknown;
  events: [];
  outcome: { result: unknown } | { error: { code: number; message: string } };
}

type P = Record<string, any>;
const text = new TextEncoder();
const b64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");
const zip = (files: Record<string, string | Uint8Array>) =>
  b64(
    zipSync(Object.fromEntries(Object.entries(files).map(([k, v]) => [k, typeof v === "string" ? text.encode(v) : v]))),
  );
const skillMd = (name: string, description: string, extra = "") =>
  `---\nname: ${name}\ndescription: ${description}\n${extra}---\n\n# Body\nDo it.\n`;
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);

// ---- the same fake cipher as crates/services/src/lib.rs -------------------------------------------------------
const fakeCipher = {
  canPersist: () => true,
  encrypt: (value: string) => Buffer.concat([Buffer.from("enc:"), Buffer.from(value).reverse()]),
  decrypt: (value: Buffer) => {
    if (!value.subarray(0, 4).equals(Buffer.from("enc:"))) throw new Error("Cannot decrypt.");
    return Buffer.from(value.subarray(4)).reverse().toString();
  },
};
const noStorageCipher = { ...fakeCipher, canPersist: () => false };

// ---- scratch folders ------------------------------------------------------------------------------------------
function scratch(files: P = {}, links: P = {}): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "svc-fixture-")));
  for (const [name, content] of Object.entries(files)) {
    const path = join(dir, name);
    mkdirSync(dirname(path), { recursive: true });
    if (typeof content === "string") writeFileSync(path, content);
    else if (content.dir) mkdirSync(path, { recursive: true });
    else writeFileSync(path, Buffer.from(content.b64, "base64"), content.exec ? { mode: 0o755 } : {});
  }
  for (const [name, target] of Object.entries(links)) {
    const path = join(dir, name);
    mkdirSync(dirname(path), { recursive: true });
    symlinkSync(String(target).replace("${ROOT}", dir), path);
  }
  return dir;
}

// With `zipContents`, a zip maps to a hash of its unpacked files instead of its bytes, because two zip writers
// never produce the same bytes (the Rust side applies the same rule).
function zipDigest(bytes: Buffer): string | null {
  try {
    const archive = readSkillArchive(new Uint8Array(bytes));
    const listing = Object.keys(archive.files)
      .sort()
      .map(
        (name) =>
          `${name}|${createHash("sha256")
            .update(archive.files[name] as Uint8Array)
            .digest("hex")}|${archive.executable.has(name) ? 1 : 0}`,
      );
    return `zip:${createHash("sha256").update(listing.join("\n")).digest("hex")}`;
  } catch {
    return null;
  }
}

function tree(dir: string, zipContents = false): P {
  const out: P = {};
  const walk = (current: string) => {
    for (const name of readdirSync(current).sort()) {
      const path = join(current, name);
      const key = path.slice(dir.length + 1).replaceAll("\\", "/");
      const stat = lstatSync(path);
      if (stat.isSymbolicLink()) out[key] = "<link>";
      else if (stat.isDirectory()) {
        out[`${key}/`] = "";
        walk(path);
      } else {
        const bytes = readFileSync(path);
        let value: string | null = null;
        try {
          value = key.endsWith(".zip") ? null : new TextDecoder("utf-8", { fatal: true }).decode(bytes);
        } catch {
          value = null;
        }
        const zipped = zipContents && key.endsWith(".zip") ? zipDigest(bytes) : null;
        out[key] = zipped ?? value ?? `sha256:${createHash("sha256").update(bytes).digest("hex")}`;
      }
    }
  };
  walk(dir);
  return out;
}

const scrub = (dir: string, value: string) => value.replaceAll(dir, "${ROOT}");

function messageOf(error: unknown): string {
  let current: any = error;
  for (
    let depth = 0;
    depth < 6 && current && typeof current === "object" && "cause" in current && current.cause;
    depth++
  )
    current = current.cause;
  return current instanceof Error ? current.message : String(current);
}

async function settle(dir: string, effect: Effect.Effect<any, any>): Promise<P> {
  const result = await Effect.runPromise(Effect.result(effect));
  return Result.isFailure(result) ? { error: scrub(dir, messageOf(result.failure)) } : { ok: result.success ?? null };
}

async function attempt(dir: string, run: () => unknown): Promise<P> {
  try {
    return { ok: (await run()) ?? null };
  } catch (error) {
    return { error: scrub(dir, messageOf(error)) };
  }
}

function normalizeDetail(value: unknown, bundleHash = false): unknown {
  if (Array.isArray(value)) return value.map((item) => normalizeDetail(item, bundleHash));
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [
        k,
        k === "updatedAt" ? "<time>" : bundleHash && k === "bundleSha256" ? "<sha>" : normalizeDetail(v, bundleHash),
      ]),
    );
  return value;
}

// ---- TypeScript runners ---------------------------------------------------------------------------------------------
async function runScenario(method: string, p: P): Promise<unknown> {
  switch (method) {
    case "services:skills.learning": {
      const dir = scratch(p.files, p.links);
      try {
        const store = new SkillLearningPreferenceStore(join(dir, "pref.json"));
        const results: P[] = [];
        for (const op of p.ops) {
          if (op.op === "load") results.push(await settle(dir, store.load().pipe(Effect.map(() => store.get().mode))));
          else results.push(await settle(dir, store.set({ mode: op.mode }).pipe(Effect.map((v) => v.mode))));
        }
        return { results, tree: tree(dir) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:skills.managedSync": {
      const dir = scratch(p.files, p.links);
      try {
        const collisions: string[] = [];
        const failures: string[] = [];
        const workspace = join(dir, p.workspace ?? "ws");
        const service = new ManagedSkillService(
          join(dir, "source.md"),
          (target) => collisions.push(target),
          (target) => failures.push(target),
          p.slug,
        );
        const outcomes: P[] = [];
        for (let run = 0; run < (p.runs ?? 1); run++) {
          collisions.length = 0;
          failures.length = 0;
          await Effect.runPromise(service.syncAgent({ workspacePath: workspace } as never));
          const rel = (path: string) => path.slice(dir.length + 1);
          outcomes.push(
            failures.includes(workspace)
              ? { workspaceFailure: true }
              : { collisions: collisions.map(rel).sort(), failures: failures.map(rel).sort() },
          );
        }
        return { outcomes, tree: tree(dir) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:skills.managedList": {
      const dir = scratch(p.files, p.links);
      try {
        const agent = { workspacePath: join(dir, p.workspace ?? "ws"), provider: p.provider };
        const result = await Effect.runPromise(Effect.result(listManagedSkillsForChat(agent as never)));
        return Result.isFailure(result)
          ? { workspaceFailure: true }
          : { skills: [...result.success].sort((a, b) => a.slug.localeCompare(b.slug)) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:skills.localLibrary": {
      const dir = scratch(p.files, p.links);
      try {
        const workspacePath = join(dir, p.workspace ?? "ws");
        const library = new LocalSkillLibrary(join(dir, "library"), () => [{ id: "agent-1", workspacePath } as never]);
        const bytes = (op: P) => new Uint8Array(Buffer.from(op.b64, "base64"));
        const results: P[] = [];
        for (const op of p.ops) {
          let effect: Effect.Effect<any, any>;
          switch (op.op) {
            case "list":
              effect = library.listWithUnreadable().pipe(
                Effect.map((l) => ({
                  skills: l.skills,
                  unreadable: [...l.unreadable].sort((a, b) => a.skillId.localeCompare(b.skillId)),
                })),
              );
              break;
            case "get":
              effect = library.get(op.id, op.revision);
              break;
            case "revisions":
              effect = library.revisions(op.id).pipe(Effect.map((r) => [...r].sort((a, b) => a - b)));
              break;
            case "create":
              effect = library.createFromBundle(bytes(op));
              break;
            case "revise":
              effect = library.reviseFromBundle(op.id, op.expected, bytes(op));
              break;
            case "createSource":
              effect = library.create(op.agent ?? "agent-1", op.source);
              break;
            case "reviseSource":
              effect = library.revise(op.agent ?? "agent-1", op.id, op.expected, op.source);
              break;
            case "withdraw":
              effect = library.withdraw(op.id, op.revision);
              break;
            default:
              effect = library
                .bundle(op.id, op.revision)
                .pipe(Effect.map((b) => createHash("sha256").update(b).digest("hex")));
          }
          results.push(normalizeDetail(await settle(dir, effect), p.zipContents === true) as P);
        }
        return { results, tree: tree(dir, p.zipContents === true) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:skills.installState": {
      const dir = scratch(p.files, p.links);
      try {
        const workspacePath = join(dir, p.workspace ?? "ws");
        const available: P = p.available ?? {};
        // The catalog answers only for the ids named in `available`; any other request fails like an offline app.
        const auth = {
          requestAuthorized: (path: string) => {
            const id = decodeURIComponent(path.split("/").pop() ?? "");
            return Object.hasOwn(available, id)
              ? Effect.succeed({ version: available[id], iconUrl: null })
              : Effect.fail(new Error("offline"));
          },
          downloadAuthorized: () => Effect.fail(new Error("offline")),
          resolveApiUrl: (value: string) => value,
        };
        const service = new SkillMarketplaceService(
          auth as never,
          () => [{ id: "agent-1", workspacePath, provider: p.provider } as never],
          undefined,
          new LocalSkillLibrary(join(dir, "library"), () => []),
        );
        const results: P[] = [];
        for (const op of p.ops) {
          switch (op.op) {
            case "list":
              results.push(await settle(dir, service.listInstalled("agent-1")));
              break;
            case "lockedIds":
              results.push(await settle(dir, service.lockedSkillIds("agent-1")));
              break;
            case "revision":
              results.push(await settle(dir, service.installedRevision("agent-1", op.skillId)));
              break;
            default:
              results.push(
                await settle(dir, readPackFolders(workspacePath).pipe(Effect.map((m) => Object.fromEntries(m)))),
              );
          }
        }
        return { results, tree: tree(dir) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:agents.store": {
      const dir = scratch(p.files, p.links);
      try {
        const known: P = p.known ?? {};
        const resolve = (command: string) => Effect.succeed((known[command] as string | undefined) ?? null);
        const store = new CustomAgentStore({
          path: join(dir, "custom-agents.json"),
          cipher: p.canPersist === false ? noStorageCipher : fakeCipher,
          resolve,
        });
        const service = {
          saveCustomAgent: (operation: () => Effect.Effect<void, any>) => operation(),
          removeCustomAgent: (_id: string, operation: () => Effect.Effect<void, any>) => operation(),
          reloadCustomAgents: () => Effect.succeed("none" as const),
          customAgentUsage: () => Effect.succeed([]),
        };
        const changes = createCustomAgentChanges({
          service: service as never,
          customAgents: store,
          resolve: resolve as never,
        });
        const results: P[] = [];
        for (const op of p.ops) {
          const agentsOf = Effect.map((r: { agents: unknown }) => r.agents);
          switch (op.op) {
            case "load":
              results.push(await settle(dir, store.load()));
              break;
            case "list":
              results.push(await settle(dir, store.list()));
              break;
            case "configs":
              results.push(await attempt(dir, () => store.configs()));
              break;
            case "save":
              results.push(await settle(dir, store.save(parseSaveCustomAgent(op.input))));
              break;
            case "remove":
              results.push(await settle(dir, store.remove(op.id)));
              break;
            case "checkEnv":
              results.push(await attempt(dir, () => store.checkEnv(op.env, op.saved)));
              break;
            case "changesSave":
              results.push(await settle(dir, changes.save(parseSaveCustomAgent(op.input)).pipe(agentsOf)));
              break;
            case "changesSaveIfUnchanged":
              results.push(
                await settle(
                  dir,
                  changes.saveIfUnchanged(parseSaveCustomAgent(op.input), op.expected ?? null).pipe(agentsOf),
                ),
              );
              break;
            default:
              results.push(await settle(dir, changes.remove(op.id).pipe(agentsOf)));
          }
        }
        return { results, tree: tree(dir) };
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
    case "services:bw.scenario":
      return bitwardenScenario(p);
    case "services:models.measure":
      return measureScenario(p);
    case "services:connectors.store":
      return connectorScenario(p);
    default:
      throw new Error(`No TypeScript scenario for ${method}.`);
  }
}

async function bitwardenScenario(p: P): Promise<unknown> {
  const dir = scratch(p.files, p.links);
  try {
    const calls: P[] = [];
    const rules = ((p.script ?? []) as P[]).map((r) => ({ args: r.args as string[], reply: r.reply, used: false }));
    const runCli = async (executable: string, args: string[], env: Record<string, string>) => {
      calls.push({ executable, args, env });
      const rule = rules.find((r) => !r.used && JSON.stringify(r.args) === JSON.stringify(args));
      if (!rule) throw new Error("no rule");
      rule.used = true;
      if (typeof rule.reply === "string") return rule.reply;
      if (rule.reply?.error === "backfill") throw new BitwardenKeyIdBackfillError("backfill");
      throw new Error("failed");
    };
    const found = p.cliFound !== false;
    const findCli = () =>
      found
        ? Effect.succeed({ executable: "/fake/bw" })
        : Effect.fail(new PasswordVaultError({ cause: new Error(BW_CLI_MISSING) }));
    const host = p.host
      ? {
          store: new BitwardenConnectorStore(join(dir, "store.json"), fakeCipher),
          dataDirectory: join(dir, "bwdata"),
          installCli: p.installer ? () => Effect.succeed(p.installer as string) : null,
        }
      : undefined;
    const service = new BitwardenConnectorService({ runCli, findCli: findCli as never, ...(host ? { host } : {}) });
    const results: P[] = [];
    for (const op of p.ops) {
      switch (op.op) {
        case "load":
          results.push(await settle(dir, service.load().pipe(Effect.map(() => null))));
          break;
        case "connect":
          results.push(await settle(dir, service.connect(op.key)));
          break;
        case "connectHost": {
          const first = await settle(
            dir,
            service.connectWithApiKey({
              serverUrl: op.serverUrl,
              clientId: op.clientId,
              clientSecret: op.clientSecret,
              masterPassword: op.masterPassword,
            }),
          );
          for (let i = 0; i < 400 && service.status().connecting; i++) await new Promise((r) => setTimeout(r, 5));
          results.push("error" in first ? first : { ok: service.status() });
          break;
        }
        case "disconnect":
          results.push(await settle(dir, service.disconnect()));
          break;
        case "status":
          results.push({ ok: service.status() });
          break;
        case "logins":
          results.push(await settle(dir, service.loginsFor(op.origin)));
          break;
        default:
          results.push(await settle(dir, service.secretFor(op.id, op.origin, op.kind ?? "password")));
      }
    }
    const t = tree(dir);
    if (typeof t["store.json"] === "string") {
      try {
        const record = JSON.parse(fakeCipher.decrypt(Buffer.from(JSON.parse(t["store.json"]).record, "base64")));
        record.connectedAt = 0;
        t["store.json"] = record;
      } catch {}
    }
    return { results, calls: JSON.parse(scrub(dir, JSON.stringify(calls))), tree: t };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const BW_CLI_MISSING =
  "CodeBot cannot find the Bitwarden CLI. Install bw, make sure that it works in a new terminal, then connect again.";

async function connectorScenario(p: P): Promise<unknown> {
  const dir = scratch(p.files, p.links);
  try {
    const path = join(dir, "connector.json");
    const store: any =
      p.kind === "github"
        ? new GitHubConnectorStore(path, fakeCipher)
        : p.kind === "onepassword"
          ? new OnePasswordConnectorStore(path, fakeCipher)
          : new BitwardenConnectorStore(path, fakeCipher);
    const results: P[] = [];
    for (const op of p.ops) {
      switch (op.op) {
        case "load":
          results.push(
            await settle(
              dir,
              Effect.map(store.load(), (error: Error | null) => error?.message ?? null),
            ),
          );
          break;
        case "read":
          results.push({ ok: store.read() ?? null });
          break;
        case "write": {
          let calls = 0;
          const current = () => {
            calls += 1;
            return op.currentAfter === undefined || op.currentAfter === null || calls <= op.currentAfter;
          };
          const effect = p.kind === "github" ? store.write(op.record) : store.write(op.record, current);
          results.push(
            await settle(
              dir,
              Effect.map(effect, (kept: unknown) => (kept === undefined ? true : kept)),
            ),
          );
          break;
        }
        default:
          results.push(await settle(dir, store.clear()));
      }
    }
    const t = tree(dir);
    if (typeof t["connector.json"] === "string") {
      try {
        const envelope = JSON.parse(t["connector.json"]);
        t["connector.json"] = {
          version: envelope.version,
          record: JSON.parse(fakeCipher.decrypt(Buffer.from(envelope.record, "base64"))),
        };
      } catch {}
    }
    return { results, tree: t };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const FAILURE_CODES: Record<string, string> = {
  refused: "ECONNREFUSED",
  "not-found": "ENOTFOUND",
  timeout: "ETIMEDOUT",
  unreachable: "ECONNRESET",
};

async function measureScenario(p: P): Promise<unknown> {
  const requests: P[] = [];
  const routes: P = p.routes ?? {};
  const mock = async (input: unknown, init?: { headers?: Headers }) => {
    const url = String(input);
    const headers = init?.headers ?? new Headers();
    requests.push({
      url,
      authorization: headers.has("authorization"),
      extraHeaders: [...headers.keys()].filter((k) => k !== "accept" && k !== "authorization").sort(),
      accept: headers.get("accept"),
    });
    const route = routes[url];
    if (!route) throw Object.assign(new Error("refused"), { code: "ECONNREFUSED" });
    if (route.failure)
      throw Object.assign(new Error(route.failure), { code: FAILURE_CODES[route.failure] ?? "EOTHER" });
    const status = route.status ?? 200;
    const body =
      route.body === undefined ? "" : typeof route.body === "string" ? route.body : JSON.stringify(route.body);
    return new Response(status >= 300 && status < 400 ? null : body, { status });
  };
  vi.stubGlobal("fetch", mock);
  try {
    const target = p.target as P;
    const headersOf = (c: P) => (c?.headers ?? []) as { name: string; value: string }[];
    const credentials = target.credentials
      ? serverCredentials(target.baseUrl, target.credentials.apiKey ?? null, headersOf(target.credentials))
      : null;
    const gpuCredentials = target.gpuCredentials
      ? serverCredentials(
          target.gpuStatusUrl ?? target.baseUrl,
          target.gpuCredentials.apiKey ?? null,
          headersOf(target.gpuCredentials),
        )
      : null;
    const reading: any = await Effect.runPromise(
      measureServerInTypeScript(
        { baseUrl: target.baseUrl, credentials, gpuStatusUrl: target.gpuStatusUrl ?? null, gpuCredentials },
        {
          timeoutMs: p.options.timeoutMs ?? 2000,
          knownKind: p.options.knownKind ?? null,
          knownVersion: p.options.knownVersion ?? null,
        },
      ),
    );
    if (typeof reading.responseMs === "number") reading.responseMs = 0;
    requests.sort((a, b) => (a.url < b.url ? -1 : a.url > b.url ? 1 : 0));
    return { reading, requests };
  } finally {
    vi.unstubAllGlobals();
  }
}

type P2 = P;
async function runTs(method: string, params: unknown): Promise<unknown> {
  const p = params as P2;
  switch (method) {
    case "services:agents.parseSave":
      return parseSaveCustomAgent(p.input);
    case "services:agents.parseDelete":
      return parseDeleteCustomAgent(p.input);
    case "services:agents.parseCheck":
      return parseCheckCustomAgent(p.input);
    case "services:agents.commandForm":
      return agentCommandForm(p.command, p.platform ?? process.platform);
    case "services:agents.assertArgs":
      return assertAgentArgs(p.args);
    case "services:agents.assertWindowsScript":
      return assertWindowsScriptArgs(p.executable, p.args, p.platform ?? process.platform);
    case "services:models.prometheus": {
      const names: string[] | undefined = p.names;
      return parsePrometheusText(p.text, (name) => !names || names.includes(name));
    }
    case "services:models.gpu":
      return parseGpuStatus(p.body);
    case "services:models.parseModelList":
      return parseModelList(p.entries);
    case "services:models.hostScan":
      return hostScanTargets(p.input);
    case "services:connectors.githubConfig":
      return githubAppConfig(p.env);
    default:
      return runScenario(method, p);
  }
}

// ---- canonical form for comparing (both sides apply the same rules, see crates/services/tests/conformance.rs) ----------
const OS_ERROR =
  /ENOENT|EISDIR|EEXIST|ENOTDIR|EACCES|EPERM|ELOOP|ENOTEMPTY|os error|no such file|Is a directory|Not a directory/iu;
const RANDOM_ID = /local-skill-(?!00000000-)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

function canonical(value: unknown): string {
  const walk = (v: unknown): unknown => {
    if (Array.isArray(v)) return v.map(walk);
    if (v && typeof v === "object")
      return Object.fromEntries(
        Object.entries(v as P)
          .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
          .map(([k, x]) => [k, k === "error" && typeof x === "string" && OS_ERROR.test(x) ? "<os>" : walk(x)]),
      );
    if (typeof v === "string" && (/^E[A-Z]{3,}: /u.test(v) || /\(os error \d+\)$/u.test(v))) return "<os>";
    return v;
  };
  return JSON.stringify(walk(value)).replace(RANDOM_ID, "local-skill-<new>");
}

async function outcomeOf(method: string, params: unknown): Promise<ServicesFixture["outcome"]> {
  try {
    const value = await runTs(method, params);
    return { result: value === undefined ? null : JSON.parse(JSON.stringify(value)) };
  } catch (error) {
    return { error: { code: FAILED, message: error instanceof Error ? error.message : String(error) } };
  }
}

// ---- cases ---------------------------------------------------------------------------------------------------------------
const sample = (name: string, method: string, params: P, result: unknown) => ({
  name,
  method,
  params,
  source: "sample" as const,
  events: [] as [],
  outcome: { result },
});

const recorded: Array<{ name: string; method: string; params: unknown }> = [];
const rec = (name: string, method: string, params: unknown) => recorded.push({ name, method, params });

const MANAGED = "codebot-site-hosting";
const managedSource = `---\nname: ${MANAGED}\ndescription: Hosts small sites.\n---\n\n# Hosting\n`;
const marker = (slug: string) => `{"managedBy":"codebot","slug":"${slug}","version":1}\n`;
const wsDir = { "ws/keep.txt": "x" };

// skills: learning preference
for (const [name, files, ops] of [
  ["missing-file", {}, [{ op: "load" }]],
  ["valid-ask", { "pref.json": '{"version":1,"mode":"ask"}\n' }, [{ op: "load" }]],
  ["valid-off", { "pref.json": '{"version":1,"mode":"off"}' }, [{ op: "load" }]],
  ["bad-mode", { "pref.json": '{"version":1,"mode":"sometimes"}' }, [{ op: "load" }]],
  ["bad-version", { "pref.json": '{"version":2,"mode":"ask"}' }, [{ op: "load" }]],
  ["bad-json", { "pref.json": "{nope" }, [{ op: "load" }]],
  ["not-an-object", { "pref.json": "[1]" }, [{ op: "load" }]],
  ["is-a-directory", { "pref.json/x": "1" }, [{ op: "load" }]],
  ["set-then-load", {}, [{ op: "set", mode: "ask" }, { op: "load" }]],
  [
    "set-over-existing",
    { "pref.json": '{"version":1,"mode":"off"}\n' },
    [{ op: "set", mode: "automatic" }, { op: "load" }],
  ],
] as const)
  rec(`learning-${name}`, "services:skills.learning", { files, ops });

// skills: managed sync
const syncCase = (name: string, extra: P) =>
  rec(`managed-sync-${name}`, "services:skills.managedSync", { slug: MANAGED, ...extra });
syncCase("fresh", { files: { "source.md": managedSource, ...wsDir } });
syncCase("twice", { files: { "source.md": managedSource, ...wsDir }, runs: 2 });
syncCase("update-owned", {
  files: {
    "source.md": managedSource,
    "ws/.agents/skills/codebot-site-hosting/SKILL.md": "old",
    [`ws/.agents/skills/codebot-site-hosting/.codebot-managed.json`]: marker(MANAGED),
    "ws/.claude/skills/codebot-site-hosting/SKILL.md": managedSource,
    "ws/.claude/skills/codebot-site-hosting/.codebot-managed.json": marker(MANAGED),
  },
});
syncCase("collision-no-marker", {
  files: { "source.md": managedSource, "ws/.agents/skills/codebot-site-hosting/SKILL.md": "mine" },
});
syncCase("collision-wrong-marker", {
  files: {
    "source.md": managedSource,
    "ws/.claude/skills/codebot-site-hosting/SKILL.md": "mine",
    "ws/.claude/skills/codebot-site-hosting/.codebot-managed.json": marker("other"),
  },
});
syncCase("orphan-marker-no-skill", {
  files: { "source.md": managedSource, "ws/.agents/skills/codebot-site-hosting/.codebot-managed.json": "junk" },
});
syncCase("workspace-missing", { files: { "source.md": managedSource } });
syncCase("source-invalid", { files: { "source.md": "---\nname: other\n---\n", ...wsDir } });
syncCase("source-missing", { files: wsDir });
syncCase("other-slug", {
  slug: "codebot-data",
  files: { "source.md": "---\nname: codebot-data\ndescription: Data.\n---\nBody\n", ...wsDir },
});
syncCase("folder-is-symlink", {
  files: { "source.md": managedSource, ...wsDir, "elsewhere/x": "1" },
  links: { "ws/.agents": "${ROOT}/elsewhere" },
});
syncCase("target-is-symlink", {
  files: {
    "source.md": managedSource,
    ...wsDir,
    "elsewhere/real.md": "x",
    "ws/.claude/skills/codebot-site-hosting/.keep": "",
  },
  links: { "ws/.claude/skills/codebot-site-hosting/SKILL.md": "${ROOT}/elsewhere/real.md" },
});
syncCase("marker-is-symlink", {
  files: {
    "source.md": managedSource,
    ...wsDir,
    "elsewhere/real": "x",
    "ws/.agents/skills/codebot-site-hosting/SKILL.md": "mine",
  },
  links: { "ws/.agents/skills/codebot-site-hosting/.codebot-managed.json": "${ROOT}/elsewhere/real" },
});
syncCase("workspace-is-symlink", {
  files: { "source.md": managedSource, "real-ws/keep": "1" },
  links: { ws: "${ROOT}/real-ws" },
});

// skills: managed list
const managedSkill = (folder: string, slug: string, body: string, markerText = marker(slug)) => ({
  [`ws/${folder}/${slug}/SKILL.md`]: body,
  [`ws/${folder}/${slug}/.codebot-managed.json`]: markerText,
});
const listCase = (name: string, provider: string, files: P, links: P = {}) =>
  rec(`managed-list-${name}`, "services:skills.managedList", {
    files,
    links,
    provider,
    reads: [...agentProviderDescriptor(provider as never).skillFolders],
  });
listCase("claude-valid", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: codebot-data\ndescription: Data tool.\n---\nBody"),
});
listCase("codex-agents-folder", "codex", {
  ...managedSkill(".agents/skills", "codebot-data", "---\nname: codebot-data\ndescription: Data tool.\n---\n"),
});
listCase("claude-reads-other-folder", "claude", {
  ...managedSkill(".agents/skills", "codebot-data", "---\nname: codebot-data\ndescription: x\n---\n"),
});
listCase("two-skills", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: codebot-data\ndescription: A.\n---\n"),
  ...managedSkill(
    ".claude/skills",
    "codebot-skill-creator",
    "---\r\nname: codebot-skill-creator\r\ndescription: B.\r\n---\r\nBody",
  ),
});
listCase("wrong-marker", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: codebot-data\ndescription: x\n---\n", "{}\n"),
});
listCase("name-mismatch", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: other\ndescription: x\n---\n"),
});
listCase("no-description", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: codebot-data\n---\n"),
});
listCase("description-number", "claude", {
  ...managedSkill(".claude/skills", "codebot-data", "---\nname: codebot-data\ndescription: 12\n---\n"),
});
listCase("no-frontmatter", "claude", { ...managedSkill(".claude/skills", "codebot-data", "# no front") });
listCase("bad-yaml", "claude", { ...managedSkill(".claude/skills", "codebot-data", "---\nname: [oops\n---\n") });
listCase("user-skill-no-marker", "claude", {
  "ws/.claude/skills/mine/SKILL.md": "---\nname: mine\ndescription: x\n---\n",
});
listCase("no-skill-folder", "claude", { ...wsDir });
listCase("workspace-missing", "claude", {});
listCase("stray-file-in-folder", "claude", { "ws/.claude/skills/readme.txt": "hi" });
listCase(
  "skill-file-symlink",
  "claude",
  {
    "elsewhere/x": "---\nname: codebot-data\ndescription: x\n---\n",
    "ws/.claude/skills/codebot-data/.codebot-managed.json": marker("codebot-data"),
  },
  { "ws/.claude/skills/codebot-data/SKILL.md": "${ROOT}/elsewhere/x" },
);

// skills: local library
const A = "local-skill-00000000-0000-4000-8000-000000000001";
const B = "local-skill-00000000-0000-4000-8000-000000000002";
const lib = (id: string, revision: number, b64text: string) => ({
  [`library/${id}/${revision}/bundle.zip`]: { b64: b64text },
});
const plain = zip({ "SKILL.md": skillMd("Weekly Report", "Writes the weekly report.") });
const rich = zip({
  "SKILL.md": skillMd("Rich Skill", "Has everything.", "example-prompt: Write it now\n"),
  "assets/icon.png": PNG,
  "scripts/run.sh": "echo hi\n",
});
const revisionTwo = zip({ "SKILL.md": skillMd("Weekly Report", "Writes the weekly report better.") });
const libCase = (name: string, files: P, ops: P[], links: P = {}) =>
  rec(`library-${name}`, "services:skills.localLibrary", { files, links, ops });
libCase("empty-list", {}, [{ op: "list" }]);
libCase("list-one", { ...lib(A, 1, plain) }, [{ op: "list" }]);
libCase("list-two-sorted", { ...lib(A, 1, plain), ...lib(B, 1, rich) }, [{ op: "list" }]);
libCase("list-latest-revision", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [
  { op: "list" },
  { op: "revisions", id: A },
]);
libCase("list-unreadable-bundle", { ...lib(A, 1, plain), ...lib(B, 1, b64(text.encode("not a zip"))) }, [
  { op: "list" },
]);
libCase("list-hides-managed-slug", { ...lib(A, 1, zip({ "SKILL.md": skillMd("Codebot Data", "x") })) }, [
  { op: "list" },
]);
libCase(
  "list-ignores-strangers",
  { ...lib(A, 1, plain), "library/notes.txt": "x", "library/other-folder/1/bundle.zip": "x" },
  [{ op: "list" }],
);
libCase(
  "list-folder-without-revision",
  { "library/local-skill-00000000-0000-4000-8000-000000000003/.stage-x/bundle.zip": "x" },
  [{ op: "list" }],
);
libCase("get-latest", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [{ op: "get", id: A }]);
libCase("get-revision-one", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [{ op: "get", id: A, revision: 1 }]);
libCase("get-rich", { ...lib(A, 1, rich) }, [{ op: "get", id: A }]);
libCase("get-bad-revision", { ...lib(A, 1, plain) }, [
  { op: "get", id: A, revision: 3 },
  { op: "get", id: A, revision: 0 },
]);
libCase("get-bad-id", {}, [
  { op: "get", id: "nope" },
  { op: "get", id: A },
  { op: "revisions", id: A },
]);
libCase("get-no-revisions", { [`library/${A}/.stage-1/x`]: "1" }, [{ op: "get", id: A }]);
libCase(
  "get-big-icon-ignored",
  { ...lib(A, 1, zip({ "SKILL.md": skillMd("Big", "Icon"), "assets/icon.png": new Uint8Array(600 * 1024).fill(7) })) },
  [{ op: "get", id: A }],
);
libCase(
  "get-fake-icon-ignored",
  { ...lib(A, 1, zip({ "SKILL.md": skillMd("Fake", "Icon"), "assets/icon.png": text.encode("GIF89a....") })) },
  [{ op: "get", id: A }],
);
libCase(
  "get-long-example-ignored",
  { ...lib(A, 1, zip({ "SKILL.md": skillMd("Long", "Example", `example-prompt: ${"x".repeat(1001)}\n`) })) },
  [{ op: "get", id: A }],
);
libCase("bundle-sha", { ...lib(A, 1, plain) }, [
  { op: "bundleSha", id: A, revision: 1 },
  { op: "bundleSha", id: A, revision: 2 },
]);
libCase("create-new", {}, [{ op: "create", b64: plain }, { op: "list" }]);
libCase("create-name-taken", { ...lib(A, 1, plain) }, [{ op: "create", b64: plain }]);
libCase("create-slug-clash", { ...lib(A, 1, plain) }, [
  { op: "create", b64: zip({ "SKILL.md": skillMd("weekly-report", "Other words.") }) },
]);
libCase("create-managed-slug", {}, [{ op: "create", b64: zip({ "SKILL.md": skillMd("codebot-data", "No.") }) }]);
libCase("create-invalid-zip", {}, [{ op: "create", b64: b64(text.encode("zzz")) }]);
libCase("create-no-skill-file", {}, [{ op: "create", b64: zip({ "README.md": "x" }) }]);
libCase("revise-ok", { ...lib(A, 1, plain) }, [
  { op: "revise", id: A, expected: 1, b64: revisionTwo },
  { op: "revisions", id: A },
  { op: "get", id: A },
]);
libCase("revise-stale", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [
  { op: "revise", id: A, expected: 1, b64: revisionTwo },
]);
libCase("revise-new-name", { ...lib(A, 1, plain) }, [
  { op: "revise", id: A, expected: 1, b64: zip({ "SKILL.md": skillMd("Another", "Name.") }) },
]);
libCase("revise-missing", {}, [{ op: "revise", id: A, expected: 1, b64: plain }]);
libCase("withdraw-revision", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [
  { op: "withdraw", id: A, revision: 2 },
  { op: "revisions", id: A },
]);
libCase("withdraw-last", { ...lib(A, 1, plain) }, [{ op: "withdraw", id: A, revision: 1 }, { op: "list" }]);
libCase("withdraw-missing", { ...lib(A, 1, plain) }, [{ op: "withdraw", id: A, revision: 9 }]);
libCase(
  "symlinked-bundle",
  { "elsewhere/b.zip": { b64: plain } },
  [
    { op: "get", id: A },
    { op: "bundleSha", id: A, revision: 1 },
  ],
  { [`library/${A}/1/bundle.zip`]: "${ROOT}/elsewhere/b.zip" },
);

// custom agents: parsing
const goodSave = {
  id: "my-agent",
  name: "  My Agent ",
  command: "my-agent",
  args: ["--acp"],
  env: [{ name: "API_KEY", value: "k" }],
  usagePrompt: " /usage ",
};
const parse = (name: string, input: unknown) => rec(`parse-save-${name}`, "services:agents.parseSave", { input });
parse("ok", goodSave);
parse("minimal", { id: "a", name: "A", command: "/usr/bin/a" });
parse("not-object", "x");
parse("null", null);
parse("array", []);
parse("id-missing", { ...goodSave, id: undefined });
parse("id-reserved-codex", { ...goodSave, id: "codex" });
parse("id-reserved-custom", { ...goodSave, id: "custom" });
parse("id-builtin-allowed-by-parse", { ...goodSave, id: "cursor" });
parse("id-uppercase", { ...goodSave, id: "My-Agent" });
parse("id-leading-dash", { ...goodSave, id: "-a" });
parse("id-40-chars", { ...goodSave, id: "a".repeat(40) });
parse("id-41-chars", { ...goodSave, id: "a".repeat(41) });
parse("name-missing", { ...goodSave, name: undefined });
parse("name-blank", { ...goodSave, name: "   " });
parse("name-80", { ...goodSave, name: "n".repeat(80) });
parse("name-81", { ...goodSave, name: "n".repeat(81) });
parse("name-number", { ...goodSave, name: 5 });
parse("command-spaces", { ...goodSave, command: "my agent" });
parse("command-padded", { ...goodSave, command: " my-agent" });
parse("command-home", { ...goodSave, command: "~/bin/agent" });
parse("command-relative", { ...goodSave, command: "./agent" });
parse("command-newline", { ...goodSave, command: "a\nb" });
parse("command-too-long", { ...goodSave, command: `/${"a".repeat(1024)}` });
parse("command-windows-drive-posix", { ...goodSave, command: "C:\\bin\\agent.exe" });
parse("command-name-129", { ...goodSave, command: "a".repeat(129) });
parse("args-default", { ...goodSave, args: undefined });
parse("args-null", { ...goodSave, args: null });
parse("args-32", { ...goodSave, args: Array.from({ length: 32 }, () => "x") });
parse("args-33", { ...goodSave, args: Array.from({ length: 33 }, () => "x") });
parse("args-newline", { ...goodSave, args: ["a\nb"] });
parse("args-nul", { ...goodSave, args: ["a\0b"] });
parse("args-long", { ...goodSave, args: ["x".repeat(1025)] });
parse("args-number", { ...goodSave, args: [1] });
parse("env-default", { ...goodSave, env: undefined });
parse("env-null-value", { ...goodSave, env: [{ name: "TOKEN", value: null }] });
parse("env-missing-value", { ...goodSave, env: [{ name: "TOKEN" }] });
parse("env-bad-name", { ...goodSave, env: [{ name: "1X", value: "a" }] });
parse("env-dash-name", { ...goodSave, env: [{ name: "A-B", value: "a" }] });
parse("env-duplicate", {
  ...goodSave,
  env: [
    { name: "A", value: "a" },
    { name: "A", value: "b" },
  ],
});
parse("env-16", { ...goodSave, env: Array.from({ length: 16 }, (_, i) => ({ name: `E${i}`, value: "v" })) });
parse("env-17", { ...goodSave, env: Array.from({ length: 17 }, (_, i) => ({ name: `E${i}`, value: "v" })) });
parse("env-value-4096", { ...goodSave, env: [{ name: "A", value: "v".repeat(4096) }] });
parse("env-value-4097", { ...goodSave, env: [{ name: "A", value: "v".repeat(4097) }] });
parse("env-not-array", { ...goodSave, env: {} });
parse("env-entry-not-object", { ...goodSave, env: ["A"] });
parse("usage-empty", { ...goodSave, usagePrompt: "" });
parse("usage-null", { ...goodSave, usagePrompt: null });
parse("usage-blank", { ...goodSave, usagePrompt: "   " });
parse("usage-newline", { ...goodSave, usagePrompt: "a\nb" });
parse("usage-256", { ...goodSave, usagePrompt: "u".repeat(256) });
parse("usage-257", { ...goodSave, usagePrompt: "u".repeat(257) });
parse("usage-number", { ...goodSave, usagePrompt: 1 });
rec("parse-delete-ok", "services:agents.parseDelete", { input: { id: "my-agent" } });
rec("parse-delete-bad", "services:agents.parseDelete", { input: { id: "Codex" } });
rec("parse-delete-not-object", "services:agents.parseDelete", { input: 5 });
rec("parse-check-ok", "services:agents.parseCheck", {
  input: { command: "agent", args: ["a"], env: [{ name: "K", value: null }], savedAgentId: "my-agent" },
});
rec("parse-check-minimal", "services:agents.parseCheck", { input: { command: "agent" } });
rec("parse-check-saved-null", "services:agents.parseCheck", { input: { command: "agent", savedAgentId: null } });
rec("parse-check-saved-bad", "services:agents.parseCheck", { input: { command: "agent", savedAgentId: "BAD" } });
rec("parse-check-bad-command", "services:agents.parseCheck", { input: { command: "a b" } });
for (const [i, [command, platform]] of (
  [
    ["agent", "darwin"],
    ["~/x", "darwin"],
    ["/usr/bin/x", "darwin"],
    ["x y", "darwin"],
    ["C:/x/y.exe", "win32"],
    ["C:/x/y.exe", "linux"],
    ["", "darwin"],
    ["-a", "darwin"],
    [".hidden", "darwin"],
    ["a+b_c-d.e", "darwin"],
    ["a:b", "darwin"],
    ["\tx", "darwin"],
  ] as const
).entries())
  rec(`command-form-${i}`, "services:agents.commandForm", { command, platform });
rec("assert-args-ok", "services:agents.assertArgs", { args: ["a", "b"] });
rec("assert-args-newline", "services:agents.assertArgs", { args: ["a\r"] });
rec("assert-args-many", "services:agents.assertArgs", { args: Array.from({ length: 33 }, () => "x") });
rec("windows-script-cmd-bad-arg", "services:agents.assertWindowsScript", {
  executable: "C:\\x\\a.cmd",
  args: ["a b"],
  platform: "win32",
});
rec("windows-script-bat-ok", "services:agents.assertWindowsScript", {
  executable: "C:\\x\\a.BAT",
  args: ["--a=1", "c:/d"],
  platform: "win32",
});
rec("windows-script-quote-in-path", "services:agents.assertWindowsScript", {
  executable: 'C:\\x"\\a.cmd',
  args: ["a"],
  platform: "win32",
});
rec("windows-script-exe-any-arg", "services:agents.assertWindowsScript", {
  executable: "C:\\x\\a.exe",
  args: ["a b"],
  platform: "win32",
});
rec("windows-script-not-windows", "services:agents.assertWindowsScript", {
  executable: "/x/a.cmd",
  args: ["a b"],
  platform: "linux",
});
rec("windows-script-empty-arg", "services:agents.assertWindowsScript", {
  executable: "a.cmd",
  args: [""],
  platform: "win32",
});

// custom agents: store and changes
const save = (over: P = {}) => ({
  id: "my-agent",
  name: "My Agent",
  command: "my-agent",
  args: ["--acp"],
  env: [],
  usagePrompt: null,
  ...over,
});
const storeCase = (name: string, params: P) =>
  rec(`store-${name}`, "services:agents.store", { known: { "my-agent": "/usr/bin/my-agent" }, ...params });
const stored = (over: P = {}) => ({
  id: "my-agent",
  name: "My Agent",
  command: "my-agent",
  args: [],
  envNames: [],
  usagePrompt: null,
  ...over,
});
const agentFile = (agents: P[], version = 1) => `${JSON.stringify({ version, agents })}\n`;
storeCase("load-missing", { files: {}, ops: [{ op: "load" }, { op: "list" }] });
storeCase("load-file", {
  files: { "custom-agents.json": agentFile([stored()]) },
  ops: [{ op: "load" }, { op: "list" }],
});
storeCase("load-unknown-command", {
  known: {},
  files: { "custom-agents.json": agentFile([stored()]) },
  ops: [{ op: "load" }, { op: "list" }],
});
storeCase("load-bad-json-read-only", {
  files: { "custom-agents.json": "{nope" },
  ops: [{ op: "load" }, { op: "list" }, { op: "save", input: save() }, { op: "remove", id: "x" }],
});
storeCase("load-newer-version-read-only", {
  files: { "custom-agents.json": agentFile([stored()], 2) },
  ops: [{ op: "load" }, { op: "list" }, { op: "save", input: save() }],
});
storeCase("load-entry-wrong-shape", {
  files: { "custom-agents.json": agentFile([{ id: "x" }]) },
  ops: [{ op: "load" }, { op: "list" }, { op: "changesRemove", id: "x" }],
});
storeCase("load-usage-prompt-invalid-dropped", {
  files: { "custom-agents.json": agentFile([stored({ usagePrompt: "a\nb" })]) },
  ops: [{ op: "load" }, { op: "list" }],
});
storeCase("load-usage-prompt-trimmed", {
  files: { "custom-agents.json": agentFile([stored({ usagePrompt: "  /usage  " })]) },
  ops: [{ op: "load" }, { op: "list" }],
});
storeCase("load-usage-prompt-number-fails-file", {
  files: { "custom-agents.json": agentFile([stored({ usagePrompt: 5 })]) },
  ops: [{ op: "load" }, { op: "list" }],
});
storeCase("load-extra-keys-stripped-on-save", {
  files: { "custom-agents.json": agentFile([stored({ extra: 1 }), stored({ id: "two", secret: null })]) },
  ops: [{ op: "load" }, { op: "save", input: save({ id: "three", command: "x" }) }],
});
storeCase("load-directory-is-error", { files: { "custom-agents.json/x": "1" }, ops: [{ op: "load" }] });
storeCase("save-new", { files: {}, ops: [{ op: "load" }, { op: "save", input: save() }, { op: "list" }] });
storeCase("save-with-env", {
  files: {},
  ops: [
    { op: "load" },
    {
      op: "save",
      input: save({
        env: [
          { name: "A_KEY", value: "alpha" },
          { name: "B_KEY", value: "beta" },
        ],
      }),
    },
    { op: "list" },
    { op: "configs" },
  ],
});
storeCase("save-secret-roundtrip", {
  files: {},
  ops: [{ op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) }, { op: "load" }, { op: "configs" }],
});
storeCase("save-keep-secret", {
  files: {},
  ops: [
    { op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) },
    { op: "save", input: save({ name: "Renamed", env: [{ name: "A_KEY", value: null }] }) },
    { op: "configs" },
    { op: "list" },
  ],
});
storeCase("save-drop-secret", {
  files: {},
  ops: [
    { op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) },
    { op: "save", input: save({ env: [] }) },
    { op: "configs" },
  ],
});
storeCase("save-change-env-names-needs-value", {
  files: {},
  ops: [
    { op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) },
    { op: "save", input: save({ env: [{ name: "B_KEY", value: null }] }) },
  ],
});
storeCase("save-null-value-without-saved", {
  files: {},
  ops: [{ op: "save", input: save({ env: [{ name: "A_KEY", value: null }] }) }],
});
storeCase("save-no-secure-storage", {
  canPersist: false,
  files: {},
  ops: [
    { op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) },
    { op: "save", input: save() },
    { op: "list" },
  ],
});
storeCase("save-replaces-same-id", {
  files: {},
  ops: [{ op: "save", input: save() }, { op: "save", input: save({ command: "other", args: ["x"] }) }, { op: "list" }],
});
storeCase("save-keeps-order", {
  files: {},
  ops: [
    { op: "save", input: save({ id: "b-agent", command: "b" }) },
    { op: "save", input: save({ id: "a-agent", command: "a" }) },
    { op: "save", input: save({ id: "b-agent", command: "b2" }) },
    { op: "list" },
  ],
});
storeCase("save-limit-16", {
  files: { "custom-agents.json": agentFile(Array.from({ length: 16 }, (_, i) => stored({ id: `agent-${i}` }))) },
  ops: [
    { op: "load" },
    { op: "save", input: save({ id: "agent-new" }) },
    { op: "save", input: save({ id: "agent-3", name: "Edit" }) },
  ],
});
storeCase("remove-existing", {
  files: {},
  ops: [{ op: "save", input: save() }, { op: "remove", id: "my-agent" }, { op: "list" }],
});
storeCase("remove-unknown-writes-nothing", { files: {}, ops: [{ op: "remove", id: "my-agent" }] });
storeCase("secret-undecryptable-gives-no-env", {
  files: { "custom-agents.json": agentFile([stored({ envNames: ["A_KEY"], secret: "bm9wZQ==" })]) },
  ops: [{ op: "load" }, { op: "configs" }, { op: "list" }],
});
storeCase("check-env-merge", {
  files: {},
  ops: [
    { op: "save", input: save({ env: [{ name: "A_KEY", value: "alpha" }] }) },
    {
      op: "checkEnv",
      env: [
        { name: "A_KEY", value: null },
        { name: "NEW", value: "n" },
      ],
      saved: "my-agent",
    },
    { op: "checkEnv", env: [{ name: "A_KEY", value: null }] },
  ],
});
storeCase("changes-save-new-id", { files: {}, ops: [{ op: "changesSave", input: save() }] });
storeCase("changes-save-builtin-id-new", { files: {}, ops: [{ op: "changesSave", input: save({ id: "cursor" }) }] });
storeCase("changes-save-builtin-id-existing", {
  files: { "custom-agents.json": agentFile([stored({ id: "cursor" })]) },
  ops: [{ op: "load" }, { op: "changesSave", input: save({ id: "cursor", name: "Cursor 2" }) }],
});
storeCase("changes-remove", {
  files: {},
  ops: [
    { op: "changesSave", input: save() },
    { op: "changesRemove", id: "my-agent" },
    { op: "changesRemove", id: "my-agent" },
  ],
});
storeCase("changes-remove-read-only", {
  files: { "custom-agents.json": "[" },
  ops: [{ op: "load" }, { op: "changesRemove", id: "my-agent" }],
});
storeCase("save-if-unchanged-new", {
  files: {},
  ops: [{ op: "changesSaveIfUnchanged", input: save(), expected: null }, { op: "list" }],
});
storeCase("save-if-unchanged-existing-keeps-name", {
  files: {},
  ops: [
    { op: "changesSave", input: save({ usagePrompt: "/u", env: [{ name: "A_KEY", value: "alpha" }] }) },
    {
      op: "changesSaveIfUnchanged",
      input: save({
        name: "Other Name",
        usagePrompt: null,
        env: [
          { name: "A_KEY", value: "zzz" },
          { name: "Z_NEW", value: "z" },
        ],
      }),
      expected: { command: "my-agent", args: ["--acp"] },
    },
    { op: "list" },
    { op: "configs" },
  ],
});
storeCase("save-if-unchanged-command-changed", {
  files: {},
  ops: [
    { op: "changesSave", input: save() },
    { op: "changesSaveIfUnchanged", input: save(), expected: { command: "moved", args: ["--acp"] } },
  ],
});
storeCase("save-if-unchanged-args-changed", {
  files: {},
  ops: [
    { op: "changesSave", input: save() },
    { op: "changesSaveIfUnchanged", input: save(), expected: { command: "my-agent", args: [] } },
  ],
});
storeCase("save-if-unchanged-expected-null-but-exists", {
  files: {},
  ops: [
    { op: "changesSave", input: save() },
    { op: "changesSaveIfUnchanged", input: save(), expected: null },
  ],
});
storeCase("save-if-unchanged-expected-set-but-gone", {
  files: {},
  ops: [{ op: "changesSaveIfUnchanged", input: save(), expected: { command: "my-agent", args: ["--acp"] } }],
});

// bitwarden
const FOLDER = "11111111-1111-4111-8111-111111111111";
const ITEM1 = "22222222-2222-4222-8222-222222222222";
const ITEM2 = "33333333-3333-4333-8333-333333333333";
const folders = JSON.stringify([
  { id: null, name: "No folder" },
  { id: FOLDER, name: "Shared with CodeBot" },
  { id: "x", name: "Other" },
]);
const login = (id: string, over: P = {}) => ({
  id,
  name: `Login ${id.slice(0, 2)}`,
  type: 1,
  folderId: FOLDER,
  reprompt: 0,
  deletedDate: null,
  login: {
    username: "user@example.com",
    password: "pw-secret",
    totp: null,
    uris: [{ uri: "https://example.com/login", match: null }],
  },
  ...over,
});
const sync = { args: ["sync"], reply: "" };
const listFolders = (reply = folders) => ({ args: ["list", "folders"], reply });
const listItems = (items: unknown) => ({ args: ["list", "items", "--folderid", FOLDER], reply: JSON.stringify(items) });
const getItem = (id: string, item: unknown) => ({ args: ["get", "item", id], reply: JSON.stringify(item) });
const bw = (name: string, params: P) => rec(`bw-${name}`, "services:bw.scenario", params);
bw("connect-ok", { script: [sync, listFolders()], ops: [{ op: "connect", key: "KEY1" }, { op: "status" }] });
bw("connect-cli-missing", { cliFound: false, script: [], ops: [{ op: "connect", key: "K" }, { op: "status" }] });
bw("connect-no-shared-folder", {
  script: [sync, listFolders('[{"id":"a","name":"Other"}]')],
  ops: [{ op: "connect", key: "K" }, { op: "status" }],
});
bw("connect-two-shared-folders", {
  script: [
    sync,
    listFolders(
      JSON.stringify([
        { id: "a", name: "Shared with CodeBot" },
        { id: "b", name: "Shared with CodeBot" },
      ]),
    ),
  ],
  ops: [{ op: "connect", key: "K" }],
});
bw("connect-folder-null-id", {
  script: [sync, listFolders('[{"id":null,"name":"Shared with CodeBot"}]')],
  ops: [{ op: "connect", key: "K" }],
});
bw("connect-bad-folder-json", { script: [sync, listFolders("not json")], ops: [{ op: "connect", key: "K" }] });
bw("connect-folder-wrong-shape", { script: [sync, listFolders('{"a":1}')], ops: [{ op: "connect", key: "K" }] });
bw("connect-sync-fails", {
  script: [{ args: ["sync"], reply: { error: "fail" } }],
  ops: [{ op: "connect", key: "K" }, { op: "status" }],
});
bw("connect-twice-resets", {
  script: [sync, listFolders(), sync, listFolders()],
  ops: [
    { op: "connect", key: "K1" },
    { op: "connect", key: "K2" },
  ],
});
bw("disconnect", {
  script: [sync, listFolders()],
  ops: [
    { op: "connect", key: "K" },
    { op: "disconnect" },
    { op: "status" },
    { op: "logins", origin: "https://example.com" },
  ],
});
bw("logins-match", {
  script: [
    sync,
    listFolders(),
    sync,
    listItems([
      login(ITEM1),
      login(ITEM2, { login: { username: null, totp: "otpauth://x", uris: [{ uri: "https://other.org" }] } }),
    ]),
  ],
  ops: [
    { op: "connect", key: "K" },
    { op: "logins", origin: "https://example.com" },
  ],
});
bw("logins-subdomain-anywhere", {
  script: [sync, listFolders(), sync, listItems([login(ITEM1)])],
  ops: [
    { op: "connect", key: "K" },
    { op: "logins", origin: "https://app.example.com" },
  ],
});
bw("logins-exact-match-rule", {
  script: [
    sync,
    listFolders(),
    sync,
    listItems([login(ITEM1, { login: { uris: [{ uri: "https://example.com", match: 1 }] } })]),
  ],
  ops: [{ op: "connect", key: "K" }, { op: "logins", origin: "https://app.example.com" }, { op: "status" }],
});
bw("logins-filter-rules", {
  script: [
    sync,
    listFolders(),
    sync,
    listItems([
      login(ITEM1, { type: 2 }),
      login(ITEM1, { folderId: "other" }),
      login(ITEM1, { reprompt: 1 }),
      login(ITEM1, { deletedDate: "2024-01-01T00:00:00Z" }),
      login(ITEM1, { login: { uris: [{ uri: "http://example.com" }] } }),
      login(ITEM1, { login: { uris: [{ uri: "https://example.com", match: 2 }] } }),
      login(ITEM1, { login: { uris: [{ uri: null }] } }),
      login(ITEM1, { login: null }),
      login(ITEM2, { reprompt: undefined, deletedDate: "" }),
    ]),
  ],
  ops: [
    { op: "connect", key: "K" },
    { op: "logins", origin: "https://example.com" },
  ],
});
bw("logins-bad-item-shape", {
  script: [sync, listFolders(), sync, listItems([{ id: "x" }])],
  ops: [{ op: "connect", key: "K" }, { op: "logins", origin: "https://example.com" }, { op: "status" }],
});
bw("logins-cli-fails-key-mode", {
  script: [sync, listFolders(), { args: ["sync"], reply: { error: "fail" } }],
  ops: [{ op: "connect", key: "K" }, { op: "logins", origin: "https://example.com" }, { op: "status" }],
});
bw("logins-without-connection", { script: [], ops: [{ op: "logins", origin: "https://example.com" }] });
bw("secret-password", {
  script: [sync, listFolders(), sync, getItem(ITEM1, login(ITEM1))],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://example.com", kind: "password" },
  ],
});
bw("secret-totp", {
  script: [
    sync,
    listFolders(),
    sync,
    getItem(
      ITEM1,
      login(ITEM1, { login: { password: "p", totp: "otpauth://x", uris: [{ uri: "https://example.com" }] } }),
    ),
    { args: ["get", "totp", ITEM1], reply: " 123456\n" },
  ],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://example.com", kind: "totp" },
  ],
});
bw("secret-totp-missing", {
  script: [sync, listFolders(), sync, getItem(ITEM1, login(ITEM1))],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://example.com", kind: "totp" },
  ],
});
bw("secret-wrong-origin", {
  script: [sync, listFolders(), sync, getItem(ITEM1, login(ITEM1))],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://evil.example", kind: "password" },
  ],
});
bw("secret-item-id-mismatch", {
  script: [sync, listFolders(), sync, getItem(ITEM1, login(ITEM2))],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://example.com", kind: "password" },
  ],
});
bw("secret-bad-id-no-cli-call", {
  script: [sync, listFolders()],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: "../etc", origin: "https://example.com", kind: "password" },
  ],
});
bw("secret-empty-password-is-null", {
  script: [
    sync,
    listFolders(),
    sync,
    getItem(ITEM1, login(ITEM1, { login: { password: "", uris: [{ uri: "https://example.com" }] } })),
  ],
  ops: [
    { op: "connect", key: "K" },
    { op: "secret", id: ITEM1, origin: "https://example.com", kind: "password" },
  ],
});
const hostIn = {
  op: "connectHost",
  serverUrl: "https://vault.example.com/",
  clientId: " user.1234 ",
  clientSecret: " cs ",
  masterPassword: "master pw",
};
const unlockRule = (reply: unknown = "SESSIONKEY\n") => ({
  args: ["unlock", "--passwordenv", "BW_PASSWORD", "--raw"],
  reply,
});
const hostRules = [
  { args: ["status"], reply: '{"status":"unauthenticated"}' },
  { args: ["config", "server", "https://vault.example.com"], reply: "" },
  { args: ["login", "--apikey"], reply: "" },
  unlockRule(),
  sync,
  listFolders(),
];
bw("host-connect-ok", { host: true, script: hostRules, ops: [hostIn, { op: "status" }] });
bw("host-connect-already-logged-in-same-server", {
  host: true,
  script: [
    { args: ["status"], reply: '{"status":"locked","serverUrl":"https://vault.example.com"}' },
    unlockRule(),
    sync,
    listFolders(),
  ],
  ops: [hostIn],
});
bw("host-connect-logged-in-other-server", {
  host: true,
  script: [
    { args: ["status"], reply: '{"status":"locked","serverUrl":"https://other.example.com"}' },
    { args: ["logout"], reply: "" },
    hostRules[1],
    hostRules[2],
    unlockRule(),
    sync,
    listFolders(),
  ],
  ops: [hostIn],
});
bw("host-connect-sign-in-fails", {
  host: true,
  script: [hostRules[0], hostRules[1], { args: ["login", "--apikey"], reply: { error: "fail" } }],
  ops: [hostIn, { op: "status" }],
});
bw("host-connect-unlock-fails", {
  host: true,
  script: [hostRules[0], hostRules[1], hostRules[2], unlockRule({ error: "fail" })],
  ops: [hostIn, { op: "status" }],
});
bw("host-connect-unlock-empty-key", {
  host: true,
  script: [hostRules[0], hostRules[1], hostRules[2], unlockRule("  \n")],
  ops: [hostIn],
});
bw("host-connect-backfill-retries-once", {
  host: true,
  script: [
    hostRules[0],
    hostRules[1],
    hostRules[2],
    unlockRule({ error: "backfill" }),
    unlockRule(),
    sync,
    listFolders(),
  ],
  ops: [hostIn],
});
bw("host-connect-backfill-twice-fails", {
  host: true,
  script: [
    hostRules[0],
    hostRules[1],
    hostRules[2],
    unlockRule({ error: "backfill" }),
    unlockRule({ error: "backfill" }),
  ],
  ops: [hostIn],
});
bw("host-connect-folder-missing", {
  host: true,
  script: [...hostRules.slice(0, 5), listFolders("[]")],
  ops: [hostIn, { op: "status" }],
});
bw("host-connect-status-bad-json", { host: true, script: [{ args: ["status"], reply: "nope" }], ops: [hostIn] });
bw("host-connect-status-wrong-shape", {
  host: true,
  script: [{ args: ["status"], reply: '{"serverUrl":"x"}' }],
  ops: [hostIn],
});
bw("host-connect-input-invalid-http", {
  host: true,
  script: [],
  ops: [{ ...hostIn, serverUrl: "http://vault.example.com" }, { op: "status" }],
});
bw("host-connect-input-invalid-empty-secret", { host: true, script: [], ops: [{ ...hostIn, clientSecret: "  " }] });
bw("host-connect-input-invalid-query", {
  host: true,
  script: [],
  ops: [{ ...hostIn, serverUrl: "https://vault.example.com/?a=1" }],
});
bw("host-connect-input-invalid-userinfo", {
  host: true,
  script: [],
  ops: [{ ...hostIn, serverUrl: "https://u:p@vault.example.com" }],
});
bw("host-connect-server-with-port-and-path", {
  host: true,
  script: [
    hostRules[0],
    { args: ["config", "server", "https://vault.example.com:8443/bw"], reply: "" },
    hostRules[2],
    unlockRule(),
    sync,
    listFolders(),
  ],
  ops: [{ ...hostIn, serverUrl: " https://vault.example.com:8443/bw// " }],
});
bw("host-connect-cli-missing-no-installer", {
  host: true,
  cliFound: false,
  script: [],
  ops: [hostIn, { op: "status" }],
});
bw("host-connect-cli-missing-installer", {
  host: true,
  cliFound: false,
  installer: "/installed/bw",
  script: hostRules,
  ops: [hostIn],
});
bw("host-without-host-options", { script: [], ops: [hostIn] });
bw("host-disconnect-clears", {
  host: true,
  files: { "bwdata/state": "1" },
  script: hostRules,
  ops: [hostIn, { op: "disconnect" }, { op: "status" }],
});
bw("host-load-stored-then-logins", {
  host: true,
  script: [
    { args: ["status"], reply: '{"status":"locked","serverUrl":"https://vault.example.com"}' },
    unlockRule(),
    sync,
    listFolders(),
    sync,
    listItems([login(ITEM1)]),
  ],
  ops: [hostIn, { op: "disconnect" }, { op: "status" }],
});
bw("host-stored-record-unlock-on-demand", {
  host: true,
  files: {
    "store.json": `${JSON.stringify({ version: 1, record: Buffer.from(fakeCipher.encrypt(JSON.stringify({ serverUrl: "https://vault.example.com", clientId: "id", clientSecret: "secret", masterPassword: "pw", connectedAt: 5 }))).toString("base64") })}\n`,
  },
  script: [
    { args: ["status"], reply: '{"status":"locked","serverUrl":"https://vault.example.com"}' },
    unlockRule(),
    sync,
    listFolders(),
    sync,
    listItems([login(ITEM1)]),
  ],
  ops: [{ op: "load" }, { op: "status" }, { op: "logins", origin: "https://example.com" }, { op: "status" }],
});
bw("host-stored-record-unlock-fails-reports", {
  host: true,
  files: {
    "store.json": `${JSON.stringify({ version: 1, record: Buffer.from(fakeCipher.encrypt(JSON.stringify({ serverUrl: "https://vault.example.com", clientId: "id", clientSecret: "secret", masterPassword: "pw", connectedAt: 5 }))).toString("base64") })}\n`,
  },
  script: [
    { args: ["status"], reply: '{"status":"locked","serverUrl":"https://vault.example.com"}' },
    unlockRule({ error: "fail" }),
  ],
  ops: [{ op: "load" }, { op: "logins", origin: "https://example.com" }, { op: "status" }],
});

// local model servers
const prom = (name: string, textBody: string, names?: string[]) =>
  rec(`prometheus-${name}`, "services:models.prometheus", names ? { text: textBody, names } : { text: textBody });
prom("plain", "a 1\nb 2.5\n");
prom("labels", 'm{a="x",b="y z"} 3\n');
prom("escapes", 'm{a="q\\"uote",b="n\\nl",c="back\\\\slash"} 1\n');
prom("comments-and-blank", "# HELP a x\n# TYPE a gauge\n\n  a 1  \n");
prom("timestamp-ignored", "a 7 1700000000\n");
prom("special-values", "a Infinity\nb NaN\nc -Infinity\nd 1e3\ne 0x10\nf +5\ng .5\nh 5.\ni 1_0\nj 0b11\nk\nl abc\n");
prom("bad-labels", 'm{a=x} 1\nn{a="x" 2\no{="x"} 3\np{a="x",} 4\n');
prom("wanted-filter", "a 1\nb 2\nc 3\n", ["b", "c"]);
prom("space-before-brace-fails", 'm {a="x"} 1\n');
prom("space-around-equals", 'm{a = "x" , b="y"} 1\n');
prom("duplicate-label-last-wins", 'm{a="1",a="2"} 1\n');
prom("colon-names", "vllm:num_requests_running 2\n");
prom("name-starting-digit", "1a 5\n_ok 1\n");
prom("crlf", "a 1\r\nb 2\r\n");
prom("tab-separator", "a\t4\n");
prom("sample-limit", `${Array.from({ length: 8300 }, (_, i) => `m${i % 3} ${i}`).join("\n")}\n`);
const gpu = (name: string, body: string) => rec(`gpu-${name}`, "services:models.gpu", { body });
gpu(
  "json",
  JSON.stringify({
    gpus: [
      { index: 1, name: " RTX 4090 ", utilization: 55.55, memoryUsedMb: 1024, memoryTotalMb: 24576 },
      { name: "A", utilization: 101 },
      { index: "0", utilization: 0.04 },
      "skip",
      { index: -1 },
      { index: 5000, memoryUsedMb: -1 },
    ],
  }),
);
gpu("json-not-gpus", '{"x":1}');
gpu("json-bad", "{nope");
gpu("json-empty", '{"gpus":[]}');
gpu(
  "json-sorted-limit",
  JSON.stringify({ gpus: Array.from({ length: 40 }, (_, i) => ({ index: 40 - i, name: `g${i}` })) }),
);
gpu("json-fraction-memory", JSON.stringify({ gpus: [{ memoryUsedMb: 0.4 }, { memoryUsedMb: 1.5 }] }));
gpu(
  "nvidia-smi",
  'nvidia_smi_utilization_gpu_ratio{uuid="u1"} 0.375\nnvidia_smi_memory_used_bytes{uuid="u1"} 1000\nnvidia_smi_memory_total_bytes{uuid="u1"} 8000\nnvidia_smi_index{uuid="u1"} 0\nnvidia_smi_gpu_info{uuid="u1",name="Tesla T4"} 1\nnvidia_smi_utilization_gpu_ratio{uuid="u2"} 1.2\n',
);
gpu("nvidia-smi-info-only", 'nvidia_smi_gpu_info{uuid="u1",name="Tesla"} 1\n');
gpu(
  "dcgm",
  'DCGM_FI_DEV_GPU_UTIL{gpu="0",modelName="NVIDIA A100"} 42\nDCGM_FI_DEV_FB_USED{gpu="0"} 1024\nDCGM_FI_DEV_FB_FREE{gpu="0"} 3072\nDCGM_FI_DEV_FB_RESERVED{gpu="0"} 100\nDCGM_FI_DEV_GPU_UTIL{gpu="1"} 5\nDCGM_FI_DEV_FB_TOTAL{gpu="1"} 2\n',
);
gpu("dcgm-uuid-key", 'DCGM_FI_DEV_GPU_UTIL{UUID="GPU-x"} 12.34\n');
gpu("dcgm-free-only", 'DCGM_FI_DEV_FB_FREE{gpu="3"} 100\n');
gpu("unrelated-metrics", "node_load1 1\n");
gpu("empty", "");
gpu("nvidia-wins-over-dcgm", 'nvidia_smi_memory_used_bytes{gpu="0"} 5\nDCGM_FI_DEV_GPU_UTIL{gpu="0"} 9\n');
const scan = (name: string, input: string) => rec(`host-scan-${name}`, "services:models.hostScan", { input });
scan("bare-host", "gpu-box");
scan("bare-ip", "192.168.1.20");
scan("with-port", "gpu-box:9999");
scan("known-port", "gpu-box:11434");
scan("scheme-http", "http://gpu-box");
scan("scheme-https", "https://gpu-box");
scan("https-with-path", "https://gpu-box/api/v1/");
scan("http-path", "http://gpu-box/openai");
scan("localhost", "localhost");
scan("localhost-8000", "http://localhost:8000");
scan("loopback-ip-port", "127.0.0.1:1234/v1");
scan("ipv6", "[::1]");
scan("ipv6-port", "http://[fe80::1]:5000");
scan("upper-case-host", "GPU-BOX");
scan("trailing-dot", "gpu-box.");
scan("empty", "");
scan("spaces", "gpu box");
scan("padded", "  gpu-box  ");
scan("ftp", "ftp://gpu-box");
scan("userinfo", "http://u:p@gpu-box");
scan("only-user", "http://u@gpu-box");
scan("file", "file:///etc");
scan("too-long", `${"a".repeat(256)}`);
scan("max-length", "a".repeat(255));
scan("garbage", "http://");
scan("query-dropped", "http://gpu-box?x=1");
scan("hash-dropped", "http://gpu-box#frag");
scan("port-80-default", "http://gpu-box:80");
scan("idn", "http://bücher.example");
scan("percent-path", "http://gpu-box/a%20b");
const modelsUrl = "http://127.0.0.1:11434/v1/models";
const measure = (name: string, params: P) =>
  rec(`measure-${name}`, "services:models.measure", {
    options: { timeoutMs: 2000 },
    ...params,
    target: { baseUrl: "http://127.0.0.1:11434/v1", ...params.target },
  });
const modelList = {
  data: [
    { id: "llama3:8b" },
    { id: " qwen ", context_length: 32768, architecture: { input_modalities: ["image", "file"] } },
    { id: "llama3:8b" },
    { id: "" },
    5,
    { id: "big", limit: { context: 128000, output: 4096 }, reasoning: { supported_efforts: ["high", "low", "bogus"] } },
  ],
};
const base = "http://127.0.0.1:11434";
measure("generic-openai", { routes: { [modelsUrl]: { body: modelList } } });
measure("refused", { routes: {} });
measure("models-failure-kinds-timeout", { routes: { [modelsUrl]: { failure: "timeout" } } });
measure("models-failure-not-found", { routes: { [modelsUrl]: { failure: "not-found" } } });
measure("models-failure-unreachable", { routes: { [modelsUrl]: { failure: "unreachable" } } });
measure("models-redirect", { routes: { [modelsUrl]: { status: 302 } } });
measure("models-401-no-key", { routes: { [modelsUrl]: { status: 401, body: "" } } });
measure("models-401-with-key", {
  target: { credentials: { apiKey: "sk-test" } },
  routes: { [modelsUrl]: { status: 401, body: "" } },
});
measure("models-403-key-other-origin", { target: { credentials: { apiKey: "sk-test" } }, routes: {} });
measure("models-500", { routes: { [modelsUrl]: { status: 500, body: "oops" } } });
measure("models-invalid-json", { routes: { [modelsUrl]: { body: "<html>" } } });
measure("models-no-data-array", { routes: { [modelsUrl]: { body: { models: [] } } } });
measure("bad-base-url", { target: { baseUrl: "not a url" }, routes: {} });
measure("ftp-base-url", { target: { baseUrl: "ftp://x/v1" }, routes: {} });
measure("known-kind-kept-when-offline", {
  options: { timeoutMs: 2500, knownKind: "ollama", knownVersion: "0.1.2" },
  routes: {},
});
measure("timeout-seconds-rounding", { options: { timeoutMs: 2550 }, routes: { [modelsUrl]: { failure: "timeout" } } });
measure("credentials-sent-same-origin", {
  target: { credentials: { apiKey: "sk-test", headers: [{ name: "X-Org", value: "o" }] } },
  routes: { [modelsUrl]: { body: modelList } },
});
const ollamaRoutes = {
  [modelsUrl]: { body: modelList },
  [`${base}/api/version`]: { body: { version: " 0.5.1 " } },
  [`${base}/api/tags`]: { body: { models: [] } },
  [`${base}/api/ps`]: {
    body: {
      models: [
        { name: "llama3:8b", size: 5000000000, size_vram: 4000000000, expires_at: "2024-06-04T14:38:31.83753-07:00" },
        { model: "alt", size: 1, size_vram: 0, expires_at: "bad" },
        { name: "" },
        { name: "neg", size: -1, size_vram: 1.5 },
        7,
      ],
    },
  },
};
measure("ollama-full", { routes: ollamaRoutes });
measure("ollama-known-kind", {
  options: { timeoutMs: 2000, knownKind: "ollama", knownVersion: "9.9" },
  routes: { ...ollamaRoutes, [`${base}/api/version`]: { failure: "refused" } },
});
measure("ollama-ps-fails-falls-back", { routes: { ...ollamaRoutes, [`${base}/api/ps`]: { status: 404 } } });
measure("ollama-ps-bad-json", { routes: { ...ollamaRoutes, [`${base}/api/ps`]: { body: "zzz" } } });
measure("ollama-by-tags-only", {
  routes: { [modelsUrl]: { body: modelList }, [`${base}/api/tags`]: { body: { models: [{ name: "x" }] } } },
});
measure("ollama-ps-memory-sum", {
  routes: {
    ...ollamaRoutes,
    [`${base}/api/ps`]: {
      body: { models: [{ name: "a", size_vram: 10 }, { name: "b", size_vram: 5 }, { name: "c" }] },
    },
  },
});
measure("ollama-ps-no-vram", {
  routes: { ...ollamaRoutes, [`${base}/api/ps`]: { body: { models: [{ name: "a" }] } } },
});
const lmBase = "http://localhost:1234";
const lmModels = "http://localhost:1234/v1/models";
const lmRoutes = (data: unknown) => ({
  [lmModels]: { body: modelList },
  [`${lmBase}/api/v0/models`]: { body: { data } },
});
measure("lmstudio", {
  target: { baseUrl: "http://localhost:1234/v1" },
  routes: lmRoutes([{ id: "a", state: "loaded" }, { id: "b", state: "not-loaded" }, { id: " c ", state: "loaded" }, 3]),
});
measure("lmstudio-none-loaded", {
  target: { baseUrl: "http://localhost:1234/v1" },
  routes: lmRoutes([{ id: "a", state: "not-loaded" }]),
});
measure("lmstudio-empty-data", { target: { baseUrl: "http://localhost:1234/v1" }, routes: lmRoutes([]) });
measure("lmstudio-no-state-is-not-lmstudio", {
  target: { baseUrl: "http://localhost:1234/v1" },
  routes: lmRoutes([{ id: "a" }]),
});
measure("lmstudio-known-kind", {
  target: { baseUrl: "http://localhost:1234/v1" },
  options: { timeoutMs: 2000, knownKind: "lmstudio" },
  routes: lmRoutes([{ id: "a", state: "loaded" }]),
});
const vBase = "http://10.0.0.5:8000";
const vModels = `${vBase}/v1/models`;
const vllmText =
  '# TYPE vllm:num_requests_running gauge\nvllm:num_requests_running{model_name="m"} 3\nvllm:num_requests_running{model_name="n"} -1\nvllm:num_requests_waiting{model_name="m"} 2\nvllm:kv_cache_usage_perc{model_name="m"} 0.4567\nvllm:kv_cache_usage_perc{model_name="n"} 1.7\nvllm:gpu_cache_usage_perc{model_name="m"} 0.1\n';
measure("vllm", {
  target: { baseUrl: "http://10.0.0.5:8000/v1" },
  routes: {
    [vModels]: { body: modelList },
    [`${vBase}/metrics`]: { body: vllmText },
    [`${vBase}/version`]: { body: { version: "0.6.3" } },
  },
});
measure("vllm-old-cache-metric-name", {
  target: { baseUrl: "http://10.0.0.5:8000/v1" },
  routes: { [vModels]: { body: modelList }, [`${vBase}/metrics`]: { body: "vllm:gpu_cache_usage_perc 0.25\n" } },
});
measure("vllm-metrics-without-vllm-series", {
  target: { baseUrl: "http://10.0.0.5:8000/v1" },
  routes: { [vModels]: { body: modelList }, [`${vBase}/metrics`]: { body: "process_cpu 1\n" } },
});
measure("vllm-known-kind", {
  target: { baseUrl: "http://10.0.0.5:8000/v1" },
  options: { timeoutMs: 2000, knownKind: "vllm", knownVersion: "1.0" },
  routes: { [vModels]: { body: modelList }, [`${vBase}/metrics`]: { body: vllmText } },
});
measure("known-kind-openai", {
  options: { timeoutMs: 2000, knownKind: "openai" },
  routes: { [modelsUrl]: { body: modelList } },
});
measure("known-kind-wrong-falls-to-detect", {
  options: { timeoutMs: 2000, knownKind: "ollama" },
  routes: { [modelsUrl]: { body: modelList } },
});
measure("base-url-without-v1", {
  target: { baseUrl: "http://127.0.0.1:11434" },
  routes: { "http://127.0.0.1:11434/models": { body: modelList } },
});
measure("base-url-trailing-slash", {
  target: { baseUrl: "http://127.0.0.1:11434/v1/" },
  routes: { [modelsUrl]: { body: modelList } },
});
measure("base-url-custom-path", {
  target: { baseUrl: "http://127.0.0.1:9000/proxy/v1" },
  routes: {
    "http://127.0.0.1:9000/proxy/v1/models": { body: modelList },
    "http://127.0.0.1:9000/proxy/api/version": { body: { version: "1" } },
    "http://127.0.0.1:9000/proxy/api/ps": { body: { models: [] } },
  },
});
const gpuJson = { gpus: [{ index: 0, name: "RTX", utilization: 50, memoryUsedMb: 100, memoryTotalMb: 200 }] };
measure("gpu-json", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { body: gpuJson } },
});
measure("gpu-prometheus-with-key-same-origin", {
  target: {
    gpuStatusUrl: "http://127.0.0.1:11434/metrics",
    gpuCredentials: { apiKey: "sk-gpu" },
    credentials: { apiKey: "sk-test" },
  },
  routes: {
    [modelsUrl]: { body: modelList },
    "http://127.0.0.1:11434/metrics": { body: 'DCGM_FI_DEV_GPU_UTIL{gpu="0"} 1\n' },
  },
});
measure("gpu-key-not-sent-other-origin", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu", gpuCredentials: { apiKey: "sk-gpu" } },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { body: gpuJson } },
});
measure("gpu-unreachable", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList } },
});
measure("gpu-timeout", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { failure: "timeout" } },
});
measure("gpu-redirect", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { status: 301 } },
});
measure("gpu-http-404", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { status: 404 } },
});
measure("gpu-401-is-http-text", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { status: 401 } },
});
measure("gpu-invalid-body", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { [modelsUrl]: { body: modelList }, "http://127.0.0.1:9100/gpu": { body: "nothing here" } },
});
measure("gpu-url-invalid", { target: { gpuStatusUrl: "nonsense" }, routes: { [modelsUrl]: { body: modelList } } });
measure("gpu-with-server-offline", {
  target: { gpuStatusUrl: "http://127.0.0.1:9100/gpu" },
  routes: { "http://127.0.0.1:9100/gpu": { body: gpuJson } },
});
measure("model-list-limits", {
  routes: {
    [modelsUrl]: {
      body: { data: [...Array.from({ length: 300 }, (_, i) => ({ id: `m${i}` })), { id: "x".repeat(129) }] },
    },
  },
});
measure("model-details-edge", {
  routes: {
    [modelsUrl]: {
      body: {
        data: [
          { id: "a", context_length: 100 },
          { id: "b", context_length: 4096, top_provider: { max_completion_tokens: 8192 } },
          { id: "c", max_model_len: 8192, limit: { output: 1024 } },
          { id: "d", modalities: { input: ["text"] } },
          { id: "e", modalities: { input: "image" }, architecture: { input_modalities: ["pdf"] } },
          { id: "f", reasoning_efforts: ["max", "none"] },
          { id: "g", context_length: 1.5 },
        ],
      },
    },
  },
});

// connectors
for (const [name, env] of [
  ["default", {}],
  ["override-both", { CODEBOT_GITHUB_CLIENT_ID: "Iv1.abc", CODEBOT_GITHUB_APP_SLUG: "my-app" }],
  ["trimmed", { CODEBOT_GITHUB_CLIENT_ID: "  Iv1.abc  ", CODEBOT_GITHUB_APP_SLUG: "  my-app " }],
  ["blank-uses-default", { CODEBOT_GITHUB_CLIENT_ID: "   ", CODEBOT_GITHUB_APP_SLUG: "" }],
  ["bad-client-id", { CODEBOT_GITHUB_CLIENT_ID: "bad id" }],
  ["bad-slug-uppercase", { CODEBOT_GITHUB_APP_SLUG: "My-App" }],
  ["bad-slug-underscore", { CODEBOT_GITHUB_APP_SLUG: "my_app" }],
  ["client-id-dash-rejected", { CODEBOT_GITHUB_CLIENT_ID: "a-b" }],
  ["only-slug", { CODEBOT_GITHUB_APP_SLUG: "other" }],
] as const)
  rec(`github-config-${name}`, "services:connectors.githubConfig", { env });
const ghRecord = (over: P = {}) => ({
  accessToken: "ghu_secret",
  accessTokenExpiresAt: 1000,
  refreshToken: "ghr_secret",
  refreshTokenExpiresAt: 2000,
  login: "octocat",
  userId: 583231,
  avatarUrl: "https://a/x.png",
  ...over,
});
const opRecord = (over: P = {}) => ({ token: "ops_secret", accountId: "ACC1", connectedAt: 1700000000000, ...over });
const bwRecord = (over: P = {}) => ({
  serverUrl: "https://v.example.com",
  clientId: "cid",
  clientSecret: "csecret",
  masterPassword: "pw",
  connectedAt: 1700000000000,
  ...over,
});
const sealed = (record: unknown) =>
  `${JSON.stringify({ version: 1, record: Buffer.from(fakeCipher.encrypt(JSON.stringify(record))).toString("base64") })}\n`;
const kinds: Array<[string, (over?: P) => P]> = [
  ["github", ghRecord],
  ["onepassword", opRecord],
  ["bitwarden", bwRecord],
];
const conn = (name: string, params: P) => rec(`connector-${name}`, "services:connectors.store", params);
for (const [kind, make] of kinds) {
  conn(`${kind}-load-missing`, { kind, files: {}, ops: [{ op: "load" }, { op: "read" }] });
  conn(`${kind}-roundtrip`, {
    kind,
    files: {},
    ops: [{ op: "write", record: make() }, { op: "read" }, { op: "load" }, { op: "read" }],
  });
  conn(`${kind}-load-existing`, {
    kind,
    files: { "connector.json": sealed(make()) },
    ops: [{ op: "load" }, { op: "read" }],
  });
  conn(`${kind}-load-bad-json`, { kind, files: { "connector.json": "{" }, ops: [{ op: "load" }, { op: "read" }] });
  conn(`${kind}-load-wrong-version`, {
    kind,
    files: { "connector.json": '{"version":2,"record":"x"}' },
    ops: [{ op: "load" }],
  });
  conn(`${kind}-load-record-not-string`, {
    kind,
    files: { "connector.json": '{"version":1,"record":5}' },
    ops: [{ op: "load" }],
  });
  conn(`${kind}-load-bad-cipher`, {
    kind,
    files: { "connector.json": '{"version":1,"record":"bm9wZQ=="}' },
    ops: [{ op: "load" }],
  });
  conn(`${kind}-load-record-wrong-shape`, {
    kind,
    files: { "connector.json": sealed({ nope: 1 }) },
    ops: [{ op: "load" }, { op: "read" }],
  });
  conn(`${kind}-load-too-large`, { kind, files: { "connector.json": "x".repeat(65537) }, ops: [{ op: "load" }] });
  conn(`${kind}-load-just-fits`, {
    kind,
    files: { "connector.json": sealed(make()) + " ".repeat(65536 - sealed(make()).length) },
    ops: [{ op: "load" }],
  });
  conn(`${kind}-clear`, {
    kind,
    files: { "connector.json": sealed(make()) },
    ops: [{ op: "load" }, { op: "clear" }, { op: "read" }, { op: "clear" }],
  });
  conn(`${kind}-load-failure-resets-record`, {
    kind,
    files: { "connector.json": sealed(make()) },
    ops: [{ op: "load" }, { op: "read" }],
  });
  conn(`${kind}-load-directory`, { kind, files: { "connector.json/x": "1" }, ops: [{ op: "load" }] });
}
conn("github-extra-keys-ignored", {
  kind: "github",
  files: { "connector.json": sealed({ ...ghRecord(), extra: 1 }) },
  ops: [{ op: "load" }, { op: "read" }],
});
conn("github-empty-access-token", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ accessToken: "" })) },
  ops: [{ op: "load" }],
});
conn("github-empty-login", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ login: "" })) },
  ops: [{ op: "load" }],
});
conn("github-null-refresh", {
  kind: "github",
  files: {
    "connector.json": sealed(
      ghRecord({ refreshToken: null, refreshTokenExpiresAt: null, accessTokenExpiresAt: null, avatarUrl: null }),
    ),
  },
  ops: [{ op: "load" }, { op: "read" }],
});
conn("github-empty-refresh-token", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ refreshToken: "" })) },
  ops: [{ op: "load" }],
});
conn("github-mcp-proxy-ok", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ mcpProxy: { port: 8080, secret: "s".repeat(32) } })) },
  ops: [{ op: "load" }, { op: "read" }],
});
conn("github-mcp-proxy-null", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ mcpProxy: null })) },
  ops: [{ op: "load" }, { op: "read" }],
});
conn("github-mcp-proxy-short-secret", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ mcpProxy: { port: 8080, secret: "short" } })) },
  ops: [{ op: "load" }],
});
conn("github-mcp-proxy-bad-port", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ mcpProxy: { port: 0, secret: "s".repeat(32) } })) },
  ops: [{ op: "load" }],
});
conn("github-mcp-proxy-port-65536", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ mcpProxy: { port: 65536, secret: "s".repeat(32) } })) },
  ops: [{ op: "load" }],
});
conn("github-user-id-string", {
  kind: "github",
  files: { "connector.json": sealed(ghRecord({ userId: "5" })) },
  ops: [{ op: "load" }],
});
conn("onepassword-empty-token", {
  kind: "onepassword",
  files: { "connector.json": sealed(opRecord({ token: "" })) },
  ops: [{ op: "load" }],
});
conn("onepassword-null-account", {
  kind: "onepassword",
  files: { "connector.json": sealed(opRecord({ accountId: null })) },
  ops: [{ op: "load" }, { op: "read" }],
});
conn("onepassword-empty-account", {
  kind: "onepassword",
  files: { "connector.json": sealed(opRecord({ accountId: "" })) },
  ops: [{ op: "load" }],
});
conn("onepassword-write-current-false-first", {
  kind: "onepassword",
  files: {},
  ops: [{ op: "write", record: opRecord(), currentAfter: 0 }, { op: "read" }],
});
conn("onepassword-write-current-false-after", {
  kind: "onepassword",
  files: {},
  ops: [{ op: "write", record: opRecord(), currentAfter: 1 }, { op: "read" }],
});
conn("bitwarden-write-current-false-first", {
  kind: "bitwarden",
  files: {},
  ops: [{ op: "write", record: bwRecord(), currentAfter: 0 }, { op: "read" }],
});
conn("bitwarden-write-current-false-after", {
  kind: "bitwarden",
  files: {},
  ops: [{ op: "write", record: bwRecord(), currentAfter: 1 }, { op: "read" }],
});
conn("bitwarden-write-replaces", {
  kind: "bitwarden",
  files: {},
  ops: [{ op: "write", record: bwRecord() }, { op: "write", record: bwRecord({ clientId: "second" }) }, { op: "read" }],
});
conn("bitwarden-missing-field", {
  kind: "bitwarden",
  files: { "connector.json": sealed({ serverUrl: "x" }) },
  ops: [{ op: "load" }],
});
conn("bitwarden-empty-strings-allowed", {
  kind: "bitwarden",
  files: { "connector.json": sealed(bwRecord({ clientSecret: "" })) },
  ops: [{ op: "load" }, { op: "read" }],
});

// samples for private TS functions (values read from the source)
// ---- skills: install tracking from the lock file -----------------------------------------------------------------------
const sha = (content: string | Uint8Array) => createHash("sha256").update(content).digest("hex");
const installProviderOf = (provider: string) => ({
  provider,
  reads: [...agentProviderDescriptor(provider as never).skillFolders],
  cliName: agentProviderCliName(provider as never),
  allFolders: [...new Set(AGENT_PROVIDER_DESCRIPTORS.flatMap((descriptor) => [...descriptor.skillFolders]))],
});
const lockEntry = (slug: string, files: Record<string, string>, extra: P = {}) => ({
  skillId: `skill-${slug}`,
  slug,
  name: slug.replace(/-/gu, " "),
  version: 1,
  bundleSha256: "b".repeat(64),
  receiptId: `receipt-${slug}`,
  files: Object.fromEntries(Object.entries(files).map(([name, content]) => [name, sha(content)])),
  ...extra,
});
const lockFile = (...entries: P[]) =>
  JSON.stringify({ version: 1, skills: Object.fromEntries(entries.map((entry) => [entry.skillId, entry])) }, null, 2);
const copyFiles = (root: string, files: Record<string, string>) =>
  Object.fromEntries(Object.entries(files).map(([name, content]) => [`ws/${root}/${name}`, content]));
const bothCopies = (slug: string, files: Record<string, string>) => ({
  ...copyFiles(`.agents/skills/${slug}`, files),
  ...copyFiles(`.claude/skills/${slug}`, files),
});
const disabledCopy = (slug: string, files: Record<string, string>) =>
  copyFiles(`.codebot/skills-disabled/${slug}`, files);
const lockAt = (text: string) => ({ "ws/.codebot/skills-lock.json": text });
const SF = { "SKILL.md": skillMd("Report Writer", "Writes reports."), "scripts/run.sh": "echo run\n" };
const listOp = [{ op: "list" }];
const stateCase = (name: string, files: P, ops: P[] = listOp, extra: P = {}, links: P = {}) =>
  rec(`install-${name}`, "services:skills.installState", {
    ...installProviderOf("claude"),
    files,
    links,
    ops,
    ...extra,
  });
const reportLock = lockFile(lockEntry("report-writer", SF));

stateCase("no-lock-no-skills", wsDir);
stateCase("no-workspace", {});
stateCase("installed", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) });
stateCase("installed-all-ops", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) }, [
  ...listOp,
  { op: "lockedIds" },
  { op: "revision", skillId: "skill-report-writer" },
  { op: "revision", skillId: "unknown" },
  { op: "packFolders" },
]);
stateCase("update-available", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) }, listOp, {
  available: { "skill-report-writer": 3 },
});
stateCase("update-same-version", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) }, listOp, {
  available: { "skill-report-writer": 1 },
});
stateCase("update-older-catalog", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) }, listOp, {
  available: { "skill-report-writer": 0 },
});
stateCase(
  "update-hidden-when-modified",
  { ...lockAt(reportLock), ...bothCopies("report-writer", { ...SF, "SKILL.md": "edited" }) },
  listOp,
  { available: { "skill-report-writer": 9 } },
);
stateCase(
  "fractional-versions",
  { ...lockAt(lockFile(lockEntry("report-writer", SF, { version: 1.5 }))), ...bothCopies("report-writer", SF) },
  listOp,
  { available: { "skill-report-writer": 1.75 } },
);
stateCase("modified-content", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.claude/skills/report-writer/SKILL.md": "edited",
});
stateCase("modified-content-first-copy", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/scripts/run.sh": "echo changed\n",
});
stateCase("modified-extra-file", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/notes.txt": "mine",
});
stateCase("modified-extra-nested-file", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.claude/skills/report-writer/scripts/more.sh": "x",
});
stateCase("installed-with-finder-file", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/.DS_Store": "x",
  "ws/.claude/skills/report-writer/scripts/.DS_Store": "y",
});
stateCase("installed-with-cache-folder", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/scripts/__pycache__/a.pyc": "x",
  "ws/.claude/skills/report-writer/.pytest_cache/b": "y",
});
stateCase("installed-locked-cache-file-not-needed", {
  ...lockAt(lockFile(lockEntry("report-writer", { ...SF, "scripts/__pycache__/a.pyc": "zz" }))),
  ...bothCopies("report-writer", SF),
});
stateCase("modified-empty-extra-folder", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/empty/": { dir: true },
});
stateCase(
  "modified-symlink-inside",
  { ...lockAt(reportLock), ...bothCopies("report-writer", SF), "elsewhere/x": "1" },
  listOp,
  {},
  { "ws/.agents/skills/report-writer/link": "${ROOT}/elsewhere/x" },
);
stateCase(
  "installed-copy-is-symlinked-folder",
  { ...lockAt(reportLock), ...copyFiles(".claude/skills/report-writer", SF), ...copyFiles("elsewhere", SF) },
  listOp,
  {},
  { "ws/.agents/skills/report-writer": "${ROOT}/ws/elsewhere" },
);
stateCase("modified-file-is-folder", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.agents/skills/report-writer/scripts/run.sh": { dir: true },
});
stateCase("repair-missing-claude-copy", { ...lockAt(reportLock), ...copyFiles(".agents/skills/report-writer", SF) });
stateCase("repair-missing-agents-copy", { ...lockAt(reportLock), ...copyFiles(".claude/skills/report-writer", SF) });
stateCase("repair-no-copies", { ...lockAt(reportLock), "ws/keep.txt": "x" });
stateCase("repair-missing-file", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", { "SKILL.md": SF["SKILL.md"] }),
});
stateCase("repair-missing-file-one-copy", {
  ...lockAt(reportLock),
  ...copyFiles(".agents/skills/report-writer", SF),
  ...copyFiles(".claude/skills/report-writer", { "SKILL.md": SF["SKILL.md"] }),
});
stateCase("modified-wins-over-repair", {
  ...lockAt(reportLock),
  ...copyFiles(".agents/skills/report-writer", SF),
  "ws/.claude/skills/report-writer/SKILL.md": "edited",
  "ws/.claude/skills/report-writer/scripts/run.sh": SF["scripts/run.sh"],
});
stateCase("repair-file-parent-is-file", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", { "SKILL.md": SF["SKILL.md"], scripts: "not a folder" }),
});
stateCase("disabled-installed", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
  ...disabledCopy("report-writer", SF),
});
stateCase("disabled-modified", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
  ...disabledCopy("report-writer", { ...SF, "SKILL.md": "edited" }),
});
stateCase("disabled-missing-stash", { ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))) });
stateCase("disabled-but-targets-remain", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
  ...bothCopies("report-writer", SF),
});
stateCase("enabled-true-explicit", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: true }))),
  ...bothCopies("report-writer", SF),
});
stateCase("description-stored", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { description: "  Stored words.  " }))),
  ...bothCopies("report-writer", SF),
});
stateCase("description-from-skill-file", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) });
stateCase("description-from-claude-copy", { ...lockAt(reportLock), ...copyFiles(".claude/skills/report-writer", SF) });
stateCase("description-from-disabled-copy", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
  ...disabledCopy("report-writer", SF),
});
stateCase("description-blank-stored-uses-file", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { description: "   " }))),
  ...bothCopies("report-writer", SF),
});
stateCase("description-too-long-stored", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { description: "d".repeat(1025) }))),
  ...bothCopies("report-writer", SF),
});
stateCase("description-1024-stored", {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { description: "d".repeat(1024) }))),
  ...bothCopies("report-writer", SF),
});
stateCase(
  "description-no-frontmatter",
  (() => {
    const files = { "SKILL.md": "# Just text\n" };
    return { ...lockAt(lockFile(lockEntry("plain-one", files))), ...bothCopies("plain-one", files) };
  })(),
);
stateCase(
  "description-numeric-ignored",
  (() => {
    const files = { "SKILL.md": "---\nname: Num\ndescription: 12\n---\nBody\n" };
    return { ...lockAt(lockFile(lockEntry("num", files))), ...bothCopies("num", files) };
  })(),
);
stateCase(
  "description-bad-yaml-ignored",
  (() => {
    const files = { "SKILL.md": "---\nname: Bad\ndescription: [oops\n---\nBody\n" };
    return { ...lockAt(lockFile(lockEntry("bad", files))), ...bothCopies("bad", files) };
  })(),
);
stateCase(
  "description-crlf",
  (() => {
    const files = { "SKILL.md": "---\r\nname: Crlf\r\ndescription: Windows words.\r\n---\r\nBody\r\n" };
    return { ...lockAt(lockFile(lockEntry("crlf", files))), ...bothCopies("crlf", files) };
  })(),
);
stateCase(
  "two-skills-sorted",
  (() => {
    const second = { "SKILL.md": skillMd("Alpha Tool", "Alpha.") };
    return {
      ...lockAt(lockFile(lockEntry("report-writer", SF), lockEntry("alpha-tool", second))),
      ...bothCopies("report-writer", SF),
      ...bothCopies("alpha-tool", second),
    };
  })(),
);
stateCase(
  "local-and-github-ids",
  (() => {
    const files = { "SKILL.md": skillMd("Local One", "Local.") };
    const local = lockEntry("local-one", files, { skillId: "local-skill-00000000-0000-4000-8000-000000000001" });
    const remote = lockEntry("remote-one", files, { skillId: "github:owner/repo@abc:skills/remote-one" });
    return {
      ...lockAt(lockFile(local, remote)),
      ...bothCopies("local-one", files),
      ...bothCopies("remote-one", files),
    };
  })(),
  listOp,
  {
    available: { "local-skill-00000000-0000-4000-8000-000000000001": 5, "github:owner/repo@abc:skills/remote-one": 5 },
  },
);
stateCase(
  "local-skill-newer-revision-in-library",
  (() => {
    const files = { "SKILL.md": skillMd("Weekly Report", "Writes the weekly report.") };
    return {
      ...lockAt(lockFile(lockEntry("weekly-report", files, { skillId: A }))),
      ...bothCopies("weekly-report", files),
      ...lib(A, 1, plain),
      ...lib(A, 3, revisionTwo),
    };
  })(),
);
stateCase(
  "local-skill-gone-from-library",
  (() => {
    const files = { "SKILL.md": skillMd("Weekly Report", "Writes the weekly report.") };
    return {
      ...lockAt(lockFile(lockEntry("weekly-report", files, { skillId: A }))),
      ...bothCopies("weekly-report", files),
    };
  })(),
);
stateCase("unlocked-folder-skills-listed", {
  ...lockAt(reportLock),
  ...bothCopies("report-writer", SF),
  "ws/.claude/skills/other-skill/SKILL.md": skillMd("other-skill", "Other."),
  "ws/.agents/skills/agents-only/SKILL.md": skillMd("agents-only", "Agents."),
  "ws/.claude/skills/broken/SKILL.md": "no frontmatter",
});
stateCase("locked-slug-not-listed-twice", { ...lockAt(reportLock), ...bothCopies("report-writer", SF) });
stateCase(
  "unlocked-folder-skills-codex",
  {
    ...lockAt(reportLock),
    ...bothCopies("report-writer", SF),
    "ws/.claude/skills/other-skill/SKILL.md": skillMd("other-skill", "Other."),
  },
  listOp,
  installProviderOf("codex"),
);
stateCase("only-folder-skills-no-lock", { "ws/.claude/skills/other-skill/SKILL.md": skillMd("other-skill", "Other.") });

// packs: one skill with child folders
const PACK = {
  "SKILL.md": skillMd("Big Pack", "A pack."),
  "skills/big-pack-one/SKILL.md": skillMd("big-pack-one", "One."),
  "skills/big-pack-two/SKILL.md": skillMd("big-pack-two", "Two."),
  "skills/big-pack-two/assets/a.txt": "a",
};
const packEntry = lockEntry("big-pack", PACK, { folders: ["big-pack-one", "big-pack-two"] });
const packCopies = (
  slug: string,
  files: Record<string, string>,
  folders: string[],
  extra: Record<string, string> = {},
) => {
  const root: Record<string, string> = {};
  const nested: Record<string, Record<string, string>> = {};
  for (const [name, content] of Object.entries(files)) {
    const [first, child = "", ...rest] = name.split("/");
    if (first === "skills" && folders.includes(child)) {
      nested[child] = { ...nested[child], [rest.join("/")]: content };
    } else root[name] = content;
  }
  return {
    ...bothCopies(slug, root),
    ...Object.fromEntries(Object.entries(nested).flatMap(([child, set]) => Object.entries(bothCopies(child, set)))),
    ...extra,
  };
};
const PACK_FOLDERS = ["big-pack-one", "big-pack-two"];
stateCase("pack-installed", { ...lockAt(lockFile(packEntry)), ...packCopies("big-pack", PACK, PACK_FOLDERS) }, [
  ...listOp,
  { op: "packFolders" },
]);
stateCase("pack-child-modified", {
  ...lockAt(lockFile(packEntry)),
  ...packCopies("big-pack", PACK, PACK_FOLDERS),
  "ws/.claude/skills/big-pack-two/assets/a.txt": "changed",
});
stateCase(
  "pack-child-missing",
  (() => {
    const files = packCopies("big-pack", PACK, PACK_FOLDERS);
    for (const key of Object.keys(files)) if (key.includes("big-pack-one")) delete files[key];
    return { ...lockAt(lockFile(packEntry)), ...files };
  })(),
);
stateCase("pack-child-extra-file", {
  ...lockAt(lockFile(packEntry)),
  ...packCopies("big-pack", PACK, PACK_FOLDERS),
  "ws/.agents/skills/big-pack-one/extra.md": "x",
});
stateCase("pack-disabled", {
  ...lockAt(lockFile({ ...packEntry, enabled: false })),
  ...Object.fromEntries(Object.entries(packCopies("big-pack", PACK, PACK_FOLDERS)).map(([k, v]) => [k, v])),
});
stateCase(
  "pack-disabled-stashed",
  (() => {
    const root = { "SKILL.md": PACK["SKILL.md"] };
    return {
      ...lockAt(lockFile({ ...packEntry, enabled: false })),
      ...disabledCopy("big-pack", root),
      ...disabledCopy("big-pack-one", { "SKILL.md": PACK["skills/big-pack-one/SKILL.md"] }),
      ...disabledCopy("big-pack-two", { "SKILL.md": PACK["skills/big-pack-two/SKILL.md"], "assets/a.txt": "a" }),
    };
  })(),
);
stateCase(
  "pack-folders-listing-hides-children",
  { ...lockAt(lockFile(packEntry)), ...packCopies("big-pack", PACK, PACK_FOLDERS) },
  [...listOp, { op: "lockedIds" }, { op: "packFolders" }],
);

// the lock file itself
const baseEntry = lockEntry("report-writer", SF);
const badLock = (name: string, content: string) =>
  stateCase(`lock-${name}`, { ...lockAt(content), ...bothCopies("report-writer", SF) }, [
    ...listOp,
    { op: "lockedIds" },
    { op: "packFolders" },
  ]);
badLock("version-two", JSON.stringify({ version: 2, skills: {} }));
badLock("version-string", JSON.stringify({ version: "1", skills: {} }));
badLock("version-missing", JSON.stringify({ skills: {} }));
badLock("skills-missing", JSON.stringify({ version: 1 }));
badLock("skills-array", JSON.stringify({ version: 1, skills: [] }));
badLock("skills-null", JSON.stringify({ version: 1, skills: null }));
badLock("top-array", "[]");
badLock("top-null", "null");
badLock("top-number", "7");
badLock("empty-skills-ok", JSON.stringify({ version: 1, skills: {} }));
badLock("extra-keys-ok", JSON.stringify({ version: 1, skills: { a: { ...baseEntry, extra: 1 } }, other: true }));
for (const [name, patch] of [
  ["skill-id-number", { skillId: 1 }],
  ["version-id-number", { versionId: 5 }],
  ["version-id-null", { versionId: null }],
  ["slug-missing", { slug: undefined }],
  ["name-null", { name: null }],
  ["version-string", { version: "1" }],
  ["bundle-sha-missing", { bundleSha256: undefined }],
  ["receipt-missing", { receiptId: undefined }],
  ["files-array", { files: [] }],
  ["files-value-number", { files: { "SKILL.md": 1 } }],
  ["files-missing", { files: undefined }],
  ["enabled-string", { enabled: "yes" }],
  ["enabled-null", { enabled: null }],
  ["description-number", { description: 5 }],
  ["folders-string", { folders: "x" }],
  ["folders-wrong-prefix", { folders: ["other-child"] }],
  ["folders-bad-pattern", { folders: ["report-writer-Child"] }],
  ["folders-number", { folders: [1] }],
  ["folders-ok-empty", { folders: [] }],
  ["folders-long", { folders: [`report-writer-${"a".repeat(49)}`] }],
  ["folders-too-long", { folders: [`report-writer-${"a".repeat(50)}`] }],
  ["version-id-ok", { versionId: "v1" }],
] as const)
  badLock(
    `entry-${name}`,
    JSON.stringify({ version: 1, skills: { "skill-report-writer": { ...baseEntry, ...patch } } }),
  );
stateCase("lock-is-folder", { "ws/.codebot/skills-lock.json/x": "1" });
stateCase("lock-missing-ops", { "ws/keep.txt": "x" }, [
  { op: "lockedIds" },
  { op: "revision", skillId: "x" },
  { op: "packFolders" },
]);
stateCase(
  "lock-entry-order-kept",
  (() => {
    const files = { "SKILL.md": skillMd("Same Name", "Same.") };
    const first = lockEntry("same-name", files, { skillId: "z-first", name: "Same Name" });
    const second = lockEntry("same-name-b", files, { skillId: "a-second", name: "Same Name" });
    return {
      ...lockAt(lockFile(first, second)),
      ...bothCopies("same-name", files),
      ...bothCopies("same-name-b", files),
    };
  })(),
  [...listOp, { op: "lockedIds" }],
);
stateCase(
  "lock-unicode-name-description",
  (() => {
    const files = { "SKILL.md": "---\nname: Café\ndescription: Crème brûlée \u{1F600}\n---\nBody\n" };
    return { ...lockAt(lockFile(lockEntry("cafe", files, { name: "Café" }))), ...bothCopies("cafe", files) };
  })(),
);

// ---- local skills: create and revise from a folder of the agent workspace -------------------------------------------
const srcCase = (name: string, files: P, ops: P[], links: P = {}) =>
  rec(`library-source-${name}`, "services:skills.localLibrary", { files, links, ops, zipContents: true });
const srcFiles = {
  "ws/skills/weekly/SKILL.md": skillMd("Weekly Report", "Writes the weekly report."),
  "ws/skills/weekly/notes/a.txt": "a\n",
};
srcCase("create-ok", srcFiles, [{ op: "createSource", source: "skills/weekly" }, { op: "list" }]);
srcCase("create-dot-segment", srcFiles, [{ op: "createSource", source: "./skills/./weekly" }]);
srcCase(
  "create-executable-kept",
  { ...srcFiles, "ws/skills/weekly/run.sh": { b64: b64(text.encode("#!/bin/sh\n")), exec: true } },
  [{ op: "createSource", source: "skills/weekly" }],
);
srcCase("create-binary-file", { ...srcFiles, "ws/skills/weekly/assets/icon.png": { b64: b64(PNG) } }, [
  { op: "createSource", source: "skills/weekly" },
]);
srcCase(
  "create-skips-cache-and-meta",
  {
    ...srcFiles,
    "ws/skills/weekly/.git/config": "x",
    "ws/skills/weekly/node_modules/m/index.js": "x",
    "ws/skills/weekly/.DS_Store": "x",
    "ws/skills/weekly/lib/__pycache__/a.pyc": "x",
    "ws/skills/weekly/.ruff_cache/b": "x",
  },
  [{ op: "createSource", source: "skills/weekly" }],
);
srcCase(
  "create-quotes-colon-description",
  {
    "ws/skills/q/SKILL.md": "---\nname: Quoted Skill\ndescription: Use this when: the user asks\n---\n\n# Body\n",
  },
  [{ op: "createSource", source: "skills/q" }, { op: "list" }],
);
srcCase(
  "create-quotes-only-needed-lines",
  {
    "ws/skills/q/SKILL.md":
      '---\nname: Quoted Two\ndescription: Do it: now\nexample-prompt: "Already: quoted"\nlicense: MIT\n---\nBody\n',
  },
  [{ op: "createSource", source: "skills/q" }, { op: "list" }],
);
srcCase(
  "create-valid-yaml-untouched",
  { "ws/skills/q/SKILL.md": '---\nname: Plain Skill\ndescription: "Has: colon"\n---\nBody\n' },
  [{ op: "createSource", source: "skills/q" }],
);
srcCase(
  "create-crlf-frontmatter",
  { "ws/skills/q/SKILL.md": "---\r\nname: Crlf Skill\r\ndescription: Windows: words\r\n---\r\nBody\r\n" },
  [{ op: "createSource", source: "skills/q" }],
);
srcCase("create-empty-source", srcFiles, [{ op: "createSource", source: "" }]);
srcCase("create-absolute-source", srcFiles, [{ op: "createSource", source: "/etc" }]);
srcCase("create-backslash-source", srcFiles, [{ op: "createSource", source: "skills\\weekly" }]);
srcCase("create-parent-source", srcFiles, [
  { op: "createSource", source: "../ws/skills/weekly" },
  { op: "createSource", source: "skills/../skills/weekly" },
]);
srcCase("create-double-slash-source", srcFiles, [
  { op: "createSource", source: "skills//weekly" },
  { op: "createSource", source: "skills/weekly/" },
]);
srcCase("create-dot-source-is-root", srcFiles, [{ op: "createSource", source: "." }]);
srcCase("create-missing-source", srcFiles, [{ op: "createSource", source: "skills/nothing" }]);
srcCase("create-source-is-file", { ...srcFiles, "ws/skills/file.txt": "x" }, [
  { op: "createSource", source: "skills/file.txt" },
]);
srcCase("create-no-skill-file", { "ws/skills/empty/readme.md": "x" }, [{ op: "createSource", source: "skills/empty" }]);
srcCase("create-skill-file-is-folder", { "ws/skills/odd/SKILL.md/x": "1" }, [
  { op: "createSource", source: "skills/odd" },
]);
srcCase(
  "create-linked-source",
  { ...srcFiles, "elsewhere/SKILL.md": skillMd("Outside", "Outside.") },
  [{ op: "createSource", source: "skills/linked" }],
  { "ws/skills/linked": "${ROOT}/elsewhere" },
);
srcCase(
  "create-linked-parent",
  { ...srcFiles, "elsewhere/inner/SKILL.md": skillMd("Outside", "Outside.") },
  [{ op: "createSource", source: "linked/inner" }],
  { "ws/linked": "${ROOT}/elsewhere" },
);
srcCase(
  "create-link-inside-folder",
  { ...srcFiles, "elsewhere/x": "1" },
  [{ op: "createSource", source: "skills/weekly" }],
  { "ws/skills/weekly/link": "${ROOT}/elsewhere/x" },
);
srcCase(
  "create-skill-file-is-link",
  { "elsewhere/SKILL.md": skillMd("Outside", "Outside."), "ws/skills/odd/readme.md": "x" },
  [{ op: "createSource", source: "skills/odd" }],
  { "ws/skills/odd/SKILL.md": "${ROOT}/elsewhere/SKILL.md" },
);
srcCase("create-unsafe-env-file", { ...srcFiles, "ws/skills/weekly/.env": "KEY=1" }, [
  { op: "createSource", source: "skills/weekly" },
]);
srcCase("create-unsafe-private-key", { ...srcFiles, "ws/skills/weekly/my_private_key.pem": "x" }, [
  { op: "createSource", source: "skills/weekly" },
]);
srcCase("create-unsafe-nested-zip", { ...srcFiles, "ws/skills/weekly/data/backup.zip": "x" }, [
  { op: "createSource", source: "skills/weekly" },
]);
srcCase(
  "create-200-files",
  {
    "ws/skills/many/SKILL.md": skillMd("Many Files", "Lots."),
    ...Object.fromEntries(Array.from({ length: 199 }, (_, i) => [`ws/skills/many/f/${i}.txt`, "x"])),
  },
  [{ op: "createSource", source: "skills/many" }],
);
srcCase(
  "create-201-files",
  {
    "ws/skills/many/SKILL.md": skillMd("Many Files", "Lots."),
    ...Object.fromEntries(Array.from({ length: 200 }, (_, i) => [`ws/skills/many/f/${i}.txt`, "x"])),
  },
  [{ op: "createSource", source: "skills/many" }],
);
srcCase("create-no-frontmatter", { "ws/skills/bad/SKILL.md": "# Nothing here\n" }, [
  { op: "createSource", source: "skills/bad" },
]);
srcCase("create-no-name", { "ws/skills/bad/SKILL.md": "---\ndescription: Only this.\n---\nBody\n" }, [
  { op: "createSource", source: "skills/bad" },
]);
srcCase("create-unknown-agent", srcFiles, [{ op: "createSource", agent: "agent-9", source: "skills/weekly" }]);
srcCase("create-name-taken", { ...srcFiles, ...lib(A, 1, plain) }, [{ op: "createSource", source: "skills/weekly" }]);
srcCase(
  "create-slug-clash",
  { ...lib(A, 1, zip({ "SKILL.md": skillMd("weekly-report", "Other words.") })), ...srcFiles },
  [{ op: "createSource", source: "skills/weekly" }],
);
srcCase("create-managed-slug", { "ws/skills/m/SKILL.md": skillMd("codebot-data", "No.") }, [
  { op: "createSource", source: "skills/m" },
]);
srcCase("create-skill-file-only", { "ws/skills/one/SKILL.md": skillMd("Only File", "Just one file.") }, [
  { op: "createSource", source: "skills/one" },
  { op: "list" },
]);
srcCase("create-workspace-missing", {}, [{ op: "createSource", source: "skills/weekly" }]);
srcCase("revise-ok", { ...lib(A, 1, plain), ...srcFiles }, [
  { op: "reviseSource", id: A, expected: 1, source: "skills/weekly" },
  { op: "revisions", id: A },
  { op: "get", id: A },
]);
srcCase(
  "revise-changed-content",
  {
    ...lib(A, 1, plain),
    "ws/skills/v2/SKILL.md": skillMd("Weekly Report", "Writes it better.\n".trim()),
    "ws/skills/v2/extra.txt": "more",
  },
  [
    { op: "reviseSource", id: A, expected: 1, source: "skills/v2" },
    { op: "get", id: A, revision: 1 },
    { op: "get", id: A, revision: 2 },
  ],
);
srcCase("revise-stale", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo), ...srcFiles }, [
  { op: "reviseSource", id: A, expected: 1, source: "skills/weekly" },
]);
srcCase("revise-new-name", { ...lib(A, 1, plain), "ws/skills/o/SKILL.md": skillMd("Other Name", "Different.") }, [
  { op: "reviseSource", id: A, expected: 1, source: "skills/o" },
]);
srcCase("revise-stale-before-source-checked", { ...lib(A, 1, plain), ...lib(A, 2, revisionTwo) }, [
  { op: "reviseSource", id: A, expected: 1, source: "skills/nothing" },
]);
srcCase("revise-missing-skill", srcFiles, [{ op: "reviseSource", id: A, expected: 1, source: "skills/weekly" }]);
srcCase("revise-missing-source", { ...lib(A, 1, plain) }, [
  { op: "reviseSource", id: A, expected: 1, source: "skills/nothing" },
]);
srcCase("revise-unknown-agent", { ...lib(A, 1, plain), ...srcFiles }, [
  { op: "reviseSource", agent: "agent-9", id: A, expected: 1, source: "skills/weekly" },
]);
srcCase("revise-bad-id", srcFiles, [{ op: "reviseSource", id: "nope", expected: 1, source: "skills/weekly" }]);
srcCase(
  "revise-quotes-colon",
  {
    ...lib(A, 1, zip({ "SKILL.md": skillMd("Quoted Skill", "Plain words.") })),
    "ws/skills/q/SKILL.md": "---\nname: Quoted Skill\ndescription: Use this when: asked\n---\nBody\n",
  },
  [
    { op: "reviseSource", id: A, expected: 1, source: "skills/q" },
    { op: "get", id: A },
  ],
);

const samples = [
  sample(
    "bw-server-address-plain",
    "services:bw.serverAddress",
    { value: "https://vault.example.com" },
    "https://vault.example.com",
  ),
  sample(
    "bw-server-address-trailing",
    "services:bw.serverAddress",
    { value: " https://v.example.com:8443/bw// " },
    "https://v.example.com:8443/bw",
  ),
  sample("bw-server-address-http", "services:bw.serverAddress", { value: "http://v.example.com" }, null),
  sample("bw-server-address-query", "services:bw.serverAddress", { value: "https://v.example.com/?a=1" }, null),
  sample("bw-server-address-hash", "services:bw.serverAddress", { value: "https://v.example.com/#a" }, null),
  sample("bw-server-address-userinfo", "services:bw.serverAddress", { value: "https://u@v.example.com" }, null),
  sample("bw-server-address-garbage", "services:bw.serverAddress", { value: "vault" }, null),
  sample(
    "bw-server-address-default-port",
    "services:bw.serverAddress",
    { value: "https://v.example.com:443/x" },
    "https://v.example.com/x",
  ),
  sample(
    "bw-item-matches-ok",
    "services:bw.itemMatches",
    { item: login(ITEM1), folderId: FOLDER, origin: "https://example.com" },
    true,
  ),
  sample(
    "bw-item-matches-reprompt",
    "services:bw.itemMatches",
    { item: login(ITEM1, { reprompt: 1 }), folderId: FOLDER, origin: "https://example.com" },
    false,
  ),
  sample(
    "bw-item-matches-bad-shape",
    "services:bw.itemMatches",
    { item: { id: 1 }, folderId: FOLDER, origin: "https://example.com" },
    false,
  ),
  sample(
    "bw-item-matches-http-uri",
    "services:bw.itemMatches",
    {
      item: login(ITEM1, { login: { uris: [{ uri: "http://example.com" }] } }),
      folderId: FOLDER,
      origin: "https://example.com",
    },
    false,
  ),
  sample(
    "models-parsers-version",
    "services:models.parsers",
    { which: "version", body: '{"version":" 1.2.3 "}' },
    "1.2.3",
  ),
  sample(
    "models-parsers-version-empty",
    "services:models.parsers",
    { which: "version", body: '{"version":"   "}' },
    null,
  ),
  sample("models-parsers-version-number", "services:models.parsers", { which: "version", body: '{"version":3}' }, null),
  sample(
    "models-parsers-ollama-loaded-not-array",
    "services:models.parsers",
    { which: "ollamaLoaded", body: '{"models":{}}' },
    null,
  ),
  sample(
    "models-parsers-ollama-loaded-ok",
    "services:models.parsers",
    {
      which: "ollamaLoaded",
      body: '{"models":[{"name":"a","size":10,"size_vram":5,"expires_at":"2024-01-02T03:04:05Z"}]}',
    },
    [{ name: "a", sizeBytes: 10, vramBytes: 5, expiresAt: 1704164645000 }],
  ),
  sample(
    "models-parsers-lmstudio-no-state",
    "services:models.parsers",
    { which: "lmStudio", body: '{"data":[{"id":"a"}]}' },
    null,
  ),
  sample(
    "models-parsers-lmstudio-ok",
    "services:models.parsers",
    { which: "lmStudio", body: '{"data":[{"id":"a","state":"loaded"},{"id":"b","state":"not-loaded"}]}' },
    { available: 2, loaded: [{ name: "a", sizeBytes: null, vramBytes: null, expiresAt: null }] },
  ),
  sample(
    "models-parsers-vllm-metrics",
    "services:models.parsers",
    { which: "vllm", body: "vllm:num_requests_running 2\nvllm:num_requests_running 3\nvllm:kv_cache_usage_perc 0.5\n" },
    [
      { id: "kvCacheUsage", source: "vllm:kv_cache_usage_perc", value: 50 },
      { id: "requestsRunning", source: "vllm:num_requests_running", value: 5 },
    ],
  ),
  sample(
    "models-parsers-has-vllm-series",
    "services:models.parsers",
    { which: "hasVllmSeries", body: "  vllm:x 1\n" },
    true,
  ),
  sample(
    "models-parsers-has-vllm-series-comment",
    "services:models.parsers",
    { which: "hasVllmSeries", body: "# vllm:x\n" },
    false,
  ),
];

// parseModelList is exported by the TypeScript code: record it as well.
const listCases: Array<[string, unknown[]]> = [
  ["dedupe-and-trim", [{ id: "a" }, { id: " a " }, { id: "b" }]],
  ["skips-non-records", [1, "x", null, [], { id: 5 }, { id: "ok" }]],
  ["context-and-output", [{ id: "a", context_length: 8192, top_provider: { max_completion_tokens: 2048 } }]],
  ["output-not-below-context", [{ id: "a", context_length: 8192, top_provider: { max_completion_tokens: 8192 } }]],
  ["output-without-context", [{ id: "a", top_provider: { max_completion_tokens: 2048 } }]],
  ["limit-block", [{ id: "a", limit: { context: 200000, output: 8000 } }]],
  ["context-order", [{ id: "a", limit: { context: 10 }, context_length: 4096, max_model_len: 9999 }]],
  [
    "inputs",
    [
      { id: "a", modalities: { input: ["text", "image", "pdf"] } },
      { id: "b", architecture: { input_modalities: ["file"] } },
      { id: "c", modalities: { input: [] } },
    ],
  ],
  [
    "efforts",
    [
      { id: "a", reasoning: { supported_efforts: ["max", "low", "x"] } },
      { id: "b", reasoning_efforts: ["high"] },
      { id: "c", reasoning_efforts: [] },
    ],
  ],
  ["id-too-long", [{ id: "x".repeat(129) }, { id: "x".repeat(128) }]],
];
for (const [name, entries] of listCases) rec(`model-list-${name}`, "services:models.parseModelList", { entries });

// ---- harness ----------------------------------------------------------------------------------------------------------------
function load(): ServicesFixture[] {
  if (!existsSync(fixtureDir)) return [];
  return readdirSync(fixtureDir)
    .filter((file) => file.startsWith("svc-") && file.endsWith(".json"))
    .sort()
    .map((file) => JSON.parse(readFileSync(join(fixtureDir, file), "utf8")) as ServicesFixture);
}

afterEach(() => vi.unstubAllGlobals());

describe("services conformance fixtures", () => {
  if (process.env.SERVICES_WRITE_FIXTURES === "1") {
    it("writes the fixtures", async () => {
      mkdirSync(fixtureDir, { recursive: true });
      for (const file of readdirSync(fixtureDir)) if (file.startsWith("svc-")) rmSync(join(fixtureDir, file));
      let index = 0;
      const write = (fixture: Omit<ServicesFixture, "format" | "events">) => {
        index += 1;
        const file = `svc-${String(index).padStart(3, "0")}-${fixture.name}.json`;
        writeFileSync(join(fixtureDir, file), `${JSON.stringify({ format: 1, ...fixture, events: [] })}\n`);
      };
      for (const entry of recorded)
        write({ ...entry, source: "recorded", outcome: await outcomeOf(entry.method, entry.params) });
      for (const entry of samples) write(entry);
    }, 600_000);
    return;
  }

  it("has fixtures", () => {
    expect(load().length).toBeGreaterThanOrEqual(400);
  });

  it("recorded fixtures match what the TypeScript code returns now", async () => {
    const problems: string[] = [];
    for (const fixture of load().filter((f) => f.source === "recorded")) {
      const now = await outcomeOf(fixture.method, fixture.params);
      const same =
        "error" in fixture.outcome
          ? "error" in now && now.error.code === fixture.outcome.error.code
          : "result" in now && canonical(now.result) === canonical(fixture.outcome.result);
      if (!same) problems.push(`${fixture.name}: got ${JSON.stringify(now).slice(0, 400)}`);
    }
    expect(problems).toEqual([]);
  }, 600_000);
});
