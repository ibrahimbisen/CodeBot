// biome-ignore-all lint/plugin: fixture replay is deliberately untyped JSON in and out; the compared outcome is the check.
// biome-ignore-all lint/suspicious/noExplicitAny: scenario params and results are untyped JSON.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test feeds JSON fixture params to typed functions; the compared outcome is the check.
// Skill lock writes of the services crate (crates/services/src/skill_lock.rs) against the TypeScript code.
//   - Fixtures tests/conformance/fixtures/svcw-*.json hold what SkillMarketplaceService returns and leaves on disk for
//     install, installLocal, uninstall, setEnabled and chat tag scenarios (`services:skills.installState` ops). This
//     test runs the TypeScript code against them again; `cargo test -p codebot-services --test conformance` replays
//     them through the Rust code.
//   - The call sites: SkillMarketplaceService and LocalSkillLibrary run their TypeScript code when the services source
//     gives no connection or Rust did not run a call, and surface a Rust failure with its text.
//   - With the services-probe binary built, every scenario also runs through the same call sites with the Rust
//     connection (the CODEBOT_RUST_SERVICES path: real folders, the real-path methods) and must give the same results,
//     files, file modes and install receipts as the TypeScript path. Build it with
//     `cargo build -p codebot-services --bin services-probe` and set CARGO_TARGET_DIR (or CODEBOT_SERVICES_PROBE_BIN).
// Regenerate the fixtures:
//   SERVICES_WRITE_FIXTURES=1 node node_modules/vitest/vitest.mjs run src/main/rust-bridge/services-skills.test.ts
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
import { Effect, Result } from "effect";
import { zipSync } from "fflate";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { LocalSkillLibrary, quotedSkillMarkdown } from "../local-skill-library";
import { readPackFolders, SkillMarketplaceService } from "../skill-marketplace-service";
import { inspectArchive, readSkillArchive } from "../skill-package";
import type { RustEventListener } from "./client";
import { RustBridgeRpcError, RustBridgeUnavailableError } from "./client";
import { rustServicesClient, type ServicesRpc, type ServicesSource, skillFolderProvider } from "./services";
import { ServicesProbe, servicesProbeBinary } from "./test-support/services-probe";

// Home folder skills come from `homedir()`: each scenario points it at `home/` of its scratch folder.
const home = vi.hoisted(() => ({ dir: "" }));
vi.mock("node:os", async (importOriginal) => {
  const actual = await importOriginal<typeof import("node:os")>();
  const homedir = () => home.dir || actual.homedir();
  return { ...actual, homedir, default: { ...actual, homedir } };
});

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const fixtureDir = join(root, "tests", "conformance", "fixtures");
const PREFIX = "svcw-";
const METHOD = "services:skills.installState";

type P = Record<string, any>;
interface Fixture {
  format: 1;
  name: string;
  source: "recorded";
  method: string;
  params: P;
  events: [];
  outcome: { result: unknown };
}

// ---- scratch folders (the same layout rules as services.test.ts and the Rust `Scratch`) ----------------------------------
const sha = (content: string | Uint8Array) => createHash("sha256").update(content).digest("hex");
const b64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");
const encoder = new TextEncoder();

function scratch(files: P = {}, links: P = {}): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "svcw-fixture-")));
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

function zipDigest(bytes: Buffer): string | null {
  try {
    const archive = readSkillArchive(new Uint8Array(bytes));
    const listing = Object.keys(archive.files)
      .sort()
      .map((name) => `${name}|${sha(archive.files[name] as Uint8Array)}|${archive.executable.has(name) ? 1 : 0}`);
    return `zip:${sha(listing.join("\n"))}`;
  } catch {
    return null;
  }
}

/** Files and folders under `dir`. `modes` adds `<path>#mode` keys (unix permission bits) and unpacks zips. */
function tree(dir: string, modes = false): P {
  const out: P = {};
  const walk = (current: string) => {
    for (const name of readdirSync(current).sort()) {
      const path = join(current, name);
      const key = path.slice(dir.length + 1).replaceAll("\\", "/");
      const stat = lstatSync(path);
      if (modes && process.platform !== "win32" && !stat.isSymbolicLink())
        out[`${key}#mode`] = (stat.mode & 0o777).toString(8);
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
        const zipped = modes && key.endsWith(".zip") ? zipDigest(bytes) : null;
        out[key] = zipped ?? value ?? `sha256:${sha(bytes)}`;
      }
    }
  };
  walk(dir);
  return out;
}

// A new install gets a random receipt id (the same rule as `scrub_receipts` in crates/services/src/dispatch.rs).
const NEW_RECEIPT = /"receiptId": "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"/gu;
function scrubReceipts(files: P): P {
  return Object.fromEntries(
    Object.entries(files).map(([name, content]) => [
      name,
      name.endsWith("skills-lock.json") && typeof content === "string"
        ? content.replace(NEW_RECEIPT, '"receiptId": "<new>"')
        : content,
    ]),
  );
}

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
  return Result.isFailure(result)
    ? { error: messageOf(result.failure).replaceAll(dir, "${ROOT}") }
    : { ok: result.success ?? null };
}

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

function normalizeDetail(value: unknown, bundleHash: boolean): unknown {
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

// ---- the call sites under test --------------------------------------------------------------------------------------------
const noRust: ServicesSource = async () => undefined;

interface Run {
  results: P[];
  tree: P;
  receipts: string[];
}

/** One `services:skills.installState` scenario through SkillMarketplaceService with the given services source. */
async function runSkills(p: P, source: ServicesSource, modes = false): Promise<Run> {
  const dir = scratch(p.files, p.links);
  home.dir = join(dir, "home");
  const receipts: string[] = [];
  try {
    const workspacePath = join(dir, p.workspace ?? "ws");
    const available: P = p.available ?? {};
    // The catalog answers for the ids named in `available` and takes install receipts; anything else fails like an
    // offline app.
    const auth = {
      requestAuthorized: (path: string, init: { method?: string } = {}) => {
        if (init.method === "POST" && path.endsWith("/install")) {
          receipts.push(decodeURIComponent(path.split("/").at(-2) ?? ""));
          return Effect.succeed({ installed: true });
        }
        const id = decodeURIComponent(path.split("/").pop() ?? "");
        return Object.hasOwn(available, id)
          ? Effect.succeed({ version: available[id], iconUrl: null })
          : Effect.fail(new Error("offline"));
      },
      downloadAuthorized: () => Effect.fail(new Error("offline")),
      resolveApiUrl: (value: string) => value,
    };
    const agent = { id: "agent-1", workspacePath, provider: p.provider };
    const library = new LocalSkillLibrary(join(dir, "library"), () => [agent as never], source);
    const service = new SkillMarketplaceService(
      auth as never,
      () => [agent as never],
      undefined,
      library,
      undefined,
      source,
    );
    const results: P[] = [];
    for (const op of p.ops) {
      let effect: Effect.Effect<any, any>;
      switch (op.op) {
        case "list":
          effect = service.listInstalled("agent-1");
          break;
        case "lockedIds":
          effect = service.lockedSkillIds("agent-1");
          break;
        case "revision":
          effect = service.installedRevision("agent-1", op.skillId);
          break;
        case "packFolders":
          effect = readPackFolders(workspacePath).pipe(Effect.map((m) => Object.fromEntries(m)));
          break;
        case "install":
          effect = (service as any).installResolved(
            agent,
            op.detail,
            new Uint8Array(Buffer.from(op.b64, "base64")),
            op.replaceModified === true,
          );
          break;
        case "installLocal":
          effect = service.installLocal({ agentId: "agent-1", skillId: op.skillId, revision: op.revision });
          break;
        case "uninstall":
          effect = service.uninstall({ agentId: "agent-1", skillId: op.skillId, removeModified: op.removeModified });
          break;
        case "setEnabled":
          effect = service.setEnabled({ agentId: "agent-1", skillId: op.skillId, enabled: op.enabled });
          break;
        case "chatTags":
          effect = service.listInstalledForChatTags("agent-1", { problems: op.problems === true });
          break;
        default:
          throw new Error(`Unknown op ${op.op}`);
      }
      results.push(await settle(dir, effect));
    }
    return { results, tree: scrubReceipts(tree(dir, modes)), receipts };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Local skill library operations through LocalSkillLibrary. `$1`, `$2`, ... name the ids the creates gave. */
async function runLibrary(p: P, source: ServicesSource): Promise<{ results: unknown[]; tree: P }> {
  const dir = scratch(p.files, p.links);
  try {
    const agent = { id: "agent-1", workspacePath: join(dir, "ws"), provider: "claude" };
    const library = new LocalSkillLibrary(join(dir, "library"), () => [agent as never], source);
    const created: string[] = [];
    const id = (value: string) => (/^\$\d+$/u.test(value) ? (created[Number(value.slice(1)) - 1] ?? value) : value);
    const bytes = (op: P) => new Uint8Array(Buffer.from(op.b64, "base64"));
    const results: unknown[] = [];
    for (const op of p.ops) {
      let effect: Effect.Effect<any, any>;
      switch (op.op) {
        case "list":
          effect = library.listWithUnreadable();
          break;
        case "get":
          effect = library.get(id(op.id), op.revision);
          break;
        case "revisions":
          effect = library.revisions(id(op.id)).pipe(Effect.map((r) => [...r].sort((a, b) => a - b)));
          break;
        case "bundle":
          effect = library.bundle(id(op.id), op.revision).pipe(Effect.map((b) => sha(b)));
          break;
        case "create":
          effect = library.createFromBundle(bytes(op));
          break;
        case "revise":
          effect = library.reviseFromBundle(id(op.id), op.expected, bytes(op));
          break;
        case "createSource":
          effect = library.create(op.agent ?? "agent-1", op.source);
          break;
        case "reviseSource":
          effect = library.revise(op.agent ?? "agent-1", id(op.id), op.expected, op.source);
          break;
        case "withdraw":
          effect = library.withdraw(id(op.id), op.revision);
          break;
        default:
          throw new Error(`Unknown op ${op.op}`);
      }
      const outcome = await settle(dir, effect);
      if ((op.op === "create" || op.op === "createSource") && outcome.ok) created.push(outcome.ok.id);
      // Bundles made from a folder are zipped by each side's own zip writer, so their hashes differ.
      results.push(normalizeDetail(outcome, p.sourceZips === true));
    }
    // New skill ids are random: name them by creation order, so that both sides sort their folders the same way.
    const stable = (value: unknown): any =>
      JSON.parse(
        created.reduce(
          (text, made, index) => text.replaceAll(made, `local-skill-#${index + 1}`),
          JSON.stringify(value),
        ),
      );
    return { results: stable(results), tree: stable(tree(dir, true)) };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

// ---- cases ------------------------------------------------------------------------------------------------------------------
const recorded: Array<{ name: string; params: P }> = [];
const rec = (name: string, files: P, ops: P[], extra: P = {}, links: P = {}) =>
  recorded.push({
    name,
    params: { provider: "claude", ...skillFolderProvider("claude"), files, links, ops, ...extra },
  });

const skillMd = (name: string, description: string, extra = "") =>
  `---\nname: ${name}\ndescription: ${description}\n${extra}---\n\n# Body\nDo it.\n`;
const zipOf = (files: Record<string, string | Uint8Array>) =>
  zipSync(
    Object.fromEntries(
      Object.entries(files).map(([name, content]) => [
        name,
        typeof content === "string" ? encoder.encode(content) : content,
      ]),
    ),
  );
/** An install op: the bundle zip, and a detail whose slug and name come from its SKILL.md. */
const install = (id: string, files: Record<string, string | Uint8Array>, detail: P = {}, op: P = {}) => {
  const bytes = zipOf(files);
  const info = inspectArchive(bytes);
  return {
    op: "install",
    detail: { id, slug: info.slug, name: info.name, version: 1, bundleSha256: sha(bytes), ...detail },
    b64: b64(bytes),
    ...op,
  };
};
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
const lockAt = (text: string) => ({ "ws/.codebot/skills-lock.json": text });
const copyFiles = (folder: string, files: Record<string, string>) =>
  Object.fromEntries(Object.entries(files).map(([name, content]) => [`ws/${folder}/${name}`, content]));
const bothCopies = (slug: string, files: Record<string, string>) => ({
  ...copyFiles(`.agents/skills/${slug}`, files),
  ...copyFiles(`.claude/skills/${slug}`, files),
});
const disabledCopy = (slug: string, files: Record<string, string>) =>
  copyFiles(`.codebot/skills-disabled/${slug}`, files);
const ws = { "ws/keep.txt": "x" };
const list = { op: "list" };

const SF = { "SKILL.md": skillMd("Report Writer", "Writes reports."), "scripts/run.sh": "echo run\n" };
const SF2 = { "SKILL.md": skillMd("Report Writer", "Writes better reports."), "notes/tips.md": "Be brief.\n" };
const installed = { ...lockAt(lockFile(lockEntry("report-writer", SF))), ...bothCopies("report-writer", SF) };
const disabled = {
  ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
  ...disabledCopy("report-writer", SF),
};

// install: new skills
rec("install-new", ws, [
  install("skill-report-writer", SF),
  list,
  { op: "lockedIds" },
  { op: "revision", skillId: "skill-report-writer" },
]);
rec("install-no-workspace", {}, [install("skill-report-writer", SF), list]);
rec(
  "install-version-id-description-update",
  ws,
  [install("skill-report-writer", SF, { versionId: "v-7", version: 3, description: "  Writes long reports.  " }), list],
  { available: { "skill-report-writer": 5 } },
);
rec("install-bundle-mismatch", ws, [install("skill-report-writer", SF, { bundleSha256: "0".repeat(64) }), list]);
rec("install-metadata-mismatch", ws, [install("skill-report-writer", SF, { slug: "other-writer" })]);
rec("install-not-a-zip", ws, [
  {
    op: "install",
    detail: { id: "skill-x", slug: "x", name: "X", version: 1, bundleSha256: sha("junk") },
    b64: b64(encoder.encode("junk")),
  },
]);
rec("install-executable-and-nested", ws, [
  install("skill-report-writer", {
    "SKILL.md": SF["SKILL.md"],
    "scripts/deep/run.sh": "echo deep\n",
    "assets/data.bin": new Uint8Array([0, 1, 2, 255]),
  }),
  list,
]);
rec("install-wrapper-folder", ws, [
  install("skill-report-writer", { "report/SKILL.md": SF["SKILL.md"], "report/scripts/run.sh": "echo run\n" }),
  list,
]);
rec("install-array-index-names", ws, [
  install("skill-report-writer", {
    "SKILL.md": SF["SKILL.md"],
    "10": "ten\n",
    "2": "two\n",
    "b.md": "b\n",
    "a.md": "a\n",
  }),
]);
rec("install-pack", ws, [
  install("skill-big-pack", {
    "SKILL.md": skillMd("Big Pack", "A pack."),
    "skills/big-pack-one/SKILL.md": skillMd("big-pack-one", "Child one."),
    "skills/big-pack-one/notes.md": "one\n",
    "skills/big-pack-two/SKILL.md": skillMd("big-pack-two", "Child two."),
    "skills/other/SKILL.md": skillMd("other", "Not a child."),
    "skills/big-pack-Bad/SKILL.md": skillMd("big-pack-Bad", "Bad name."),
  }),
  list,
  { op: "packFolders" },
  { op: "chatTags" },
]);
rec("install-own-skill-exists", { ...ws, ...copyFiles(".agents/skills/report-writer", { "SKILL.md": "mine\n" }) }, [
  install("skill-report-writer", SF),
]);
rec("install-adopts-identical-copies", { ...ws, ...bothCopies("report-writer", SF) }, [
  install("skill-report-writer", SF),
  list,
]);
rec("install-adopts-one-identical-copy", { ...ws, ...copyFiles(".claude/skills/report-writer", SF) }, [
  install("skill-report-writer", SF),
  list,
]);
rec(
  "install-adopts-unquoted-copy",
  (() => {
    const unquoted = skillMd("Report Writer", "Writes: reports");
    return { ...ws, ...bothCopies("report-writer", { "SKILL.md": unquoted }) };
  })(),
  [
    install("skill-report-writer", {
      "SKILL.md": new TextDecoder().decode(
        quotedSkillMarkdown(encoder.encode(skillMd("Report Writer", "Writes: reports"))) ?? new Uint8Array(),
      ),
    }),
    list,
  ],
);
rec("install-copy-with-extra-file", { ...ws, ...bothCopies("report-writer", { ...SF, "extra.txt": "x" }) }, [
  install("skill-report-writer", SF),
]);
rec("install-copy-with-finder-file", { ...ws, ...bothCopies("report-writer", { ...SF, ".DS_Store": "x" }) }, [
  install("skill-report-writer", SF),
  list,
]);
rec("install-managed-slug", ws, [install("skill-hosting", { "SKILL.md": skillMd("codebot-site-hosting", "Hosts.") })]);
rec("install-disabled-folder-exists", { ...ws, ...disabledCopy("report-writer", SF) }, [
  install("skill-report-writer", SF),
]);
rec(
  "install-path-symlink",
  { ...ws, "elsewhere/keep.txt": "x" },
  [install("skill-report-writer", SF)],
  {},
  { "ws/.agents": "${ROOT}/elsewhere" },
);
rec(
  "install-lock-symlink",
  { ...ws, "elsewhere/skills-lock.json": lockFile() },
  [install("skill-report-writer", SF)],
  {},
  { "ws/.codebot/skills-lock.json": "${ROOT}/elsewhere/skills-lock.json" },
);
rec(
  "install-workspace-is-link",
  { "real/keep.txt": "x" },
  [install("skill-report-writer", SF), list],
  {},
  { ws: "${ROOT}/real" },
);
rec(
  "install-folder-taken",
  {
    ...lockAt(lockFile(lockEntry("report-writer", SF, { skillId: "skill-other" }))),
    ...bothCopies("report-writer", SF),
  },
  [install("skill-report-writer", SF)],
);
rec(
  "install-too-many",
  lockAt(lockFile(...Array.from({ length: 32 }, (_, index) => lockEntry(`s-${index}`, { "SKILL.md": "x" })))),
  [install("skill-report-writer", SF), { op: "lockedIds" }],
);
rec(
  "install-at-limit-replaces",
  {
    ...lockAt(
      lockFile(
        lockEntry("report-writer", SF),
        ...Array.from({ length: 31 }, (_, index) => lockEntry(`s-${index}`, { "SKILL.md": "x" })),
      ),
    ),
    ...bothCopies("report-writer", SF),
  },
  [install("skill-report-writer", SF2, { version: 2 }), { op: "lockedIds" }],
);
rec(
  "install-keeps-other-lock-text",
  {
    ...lockAt(
      `{"note":"keep me","version":1.0,"skills":{"z-last":${JSON.stringify({
        ...lockEntry("zed", { "SKILL.md": "z" }, { skillId: "z-last" }),
        extra: { b: 1, a: [1.5, 1e2, -0, 1e21, 0.000001, 1e-7] },
        description: 'Café \u0001   / \\ "q"',
      })},"123":${JSON.stringify(lockEntry("num", { "SKILL.md": "n" }, { skillId: "123", version: 2.5 }))}},"after":null}`,
    ),
  },
  [install("skill-report-writer", SF), { op: "lockedIds" }],
);
rec(
  "install-duplicate-lock-keys",
  lockAt(
    `{"version":1,"skills":{"a":${JSON.stringify(lockEntry("first", { "SKILL.md": "1" }, { skillId: "a" }))},"b":${JSON.stringify(
      lockEntry("second", { "SKILL.md": "2" }, { skillId: "b" }),
    )},"a":${JSON.stringify(lockEntry("third", { "SKILL.md": "3" }, { skillId: "a" }))}}}`,
  ),
  [install("skill-report-writer", SF), { op: "lockedIds" }],
);

// install: replacing an installed skill
const modifiedCopies = { ...installed, "ws/.claude/skills/report-writer/scripts/run.sh": "echo changed\n" };
rec("reinstall-modified-refused", modifiedCopies, [install("skill-report-writer", SF2, { version: 2 }), list]);
rec("reinstall-modified-confirmed", modifiedCopies, [
  install("skill-report-writer", SF2, { version: 2 }, { replaceModified: true }),
  list,
]);
rec("reinstall-same-version", installed, [install("skill-report-writer", SF), list]);
rec("reinstall-new-version", installed, [install("skill-report-writer", SF2, { version: 2, versionId: "v2" }), list]);
rec(
  "reinstall-copies-already-new",
  { ...lockAt(lockFile(lockEntry("report-writer", SF))), ...bothCopies("report-writer", SF2) },
  [install("skill-report-writer", SF2, { version: 2 }), list],
);
rec(
  "reinstall-one-copy-missing",
  { ...lockAt(lockFile(lockEntry("report-writer", SF))), ...copyFiles(".agents/skills/report-writer", SF) },
  [install("skill-report-writer", SF2, { version: 2 }), list],
);
rec("reinstall-disabled-stays-disabled", disabled, [install("skill-report-writer", SF2, { version: 2 }), list]);
rec(
  "reinstall-pack-drops-child",
  {
    ...lockAt(
      lockFile(
        lockEntry(
          "big-pack",
          {
            "SKILL.md": skillMd("Big Pack", "A pack."),
            "skills/big-pack-one/SKILL.md": skillMd("big-pack-one", "One."),
          },
          { folders: ["big-pack-one"] },
        ),
      ),
    ),
    ...bothCopies("big-pack", { "SKILL.md": skillMd("Big Pack", "A pack.") }),
    ...bothCopies("big-pack-one", { "SKILL.md": skillMd("big-pack-one", "One.") }),
  },
  [install("skill-big-pack", { "SKILL.md": skillMd("Big Pack", "A pack, smaller.") }, { version: 2 }), list],
);
const COMMIT_A = "a".repeat(40);
const COMMIT_B = "b".repeat(40);
rec(
  "github-other-commit-replaces",
  {
    ...lockAt(
      lockFile(
        lockEntry("report-writer", SF, { skillId: `github:octo/tools@${COMMIT_A}:skills/report` }),
        lockEntry("later", { "SKILL.md": "l" }, { skillId: "skill-later" }),
      ),
    ),
    ...bothCopies("report-writer", SF),
  },
  [install(`github:Octo/Tools@${COMMIT_B}:skills/report`, SF2, { version: 2 }), list, { op: "lockedIds" }],
);
rec(
  "github-other-path-is-taken",
  {
    ...lockAt(lockFile(lockEntry("report-writer", SF, { skillId: `github:octo/tools@${COMMIT_A}:skills/report` }))),
    ...bothCopies("report-writer", SF),
  },
  [install(`github:octo/tools@${COMMIT_B}:skills/other`, SF2, { version: 2 })],
);

// installLocal: local skills and their saved revisions
const LOCAL = "local-skill-00000000-0000-4000-8000-000000000001";
const localRevision = (revision: number, files: Record<string, string>) => ({
  [`library/${LOCAL}/${revision}/bundle.zip`]: { b64: b64(zipOf(files)) },
});
const LR1 = { "SKILL.md": skillMd("Local Helper", "Helps."), "a.md": "one\n" };
const LR2 = { "SKILL.md": skillMd("Local Helper", "Helps more."), "a.md": "two\n" };
const LR3 = { "SKILL.md": skillMd("Local Helper", "Helps most."), "a.md": "three\n" };
rec("install-local-new", { ...ws, ...localRevision(1, LR1), ...localRevision(2, LR2) }, [
  { op: "installLocal", skillId: LOCAL, revision: 1 },
  list,
  { op: "installLocal", skillId: LOCAL, revision: 2 },
  list,
  { op: "installLocal", skillId: LOCAL, revision: 7 },
]);
rec(
  "install-local-saved-revision-accepted",
  {
    ...lockAt(lockFile(lockEntry("local-helper", LR2, { skillId: LOCAL, version: 2, name: "Local Helper" }))),
    ...bothCopies("local-helper", LR1),
    ...localRevision(1, LR1),
    ...localRevision(2, LR2),
    ...localRevision(3, LR3),
  },
  [list, { op: "installLocal", skillId: LOCAL, revision: 3 }, list],
);
rec(
  "install-local-unknown-revision-refused",
  {
    ...lockAt(lockFile(lockEntry("local-helper", LR2, { skillId: LOCAL, version: 2, name: "Local Helper" }))),
    ...bothCopies("local-helper", { ...LR1, "a.md": "mine\n" }),
    ...localRevision(1, LR1),
    ...localRevision(2, LR2),
    ...localRevision(3, LR3),
  },
  [{ op: "installLocal", skillId: LOCAL, revision: 3 }, list],
);

// uninstall
rec("uninstall-installed", installed, [{ op: "uninstall", skillId: "skill-report-writer" }, list, { op: "lockedIds" }]);
rec("uninstall-modified-refused", modifiedCopies, [{ op: "uninstall", skillId: "skill-report-writer" }, list]);
rec("uninstall-modified-confirmed", modifiedCopies, [
  { op: "uninstall", skillId: "skill-report-writer", removeModified: true },
  list,
]);
rec("uninstall-unknown-keeps-lock-text", { ...lockAt(`{"version":1,"skills":{}, "x": 1.50}`) }, [
  { op: "uninstall", skillId: "skill-missing" },
]);
rec("uninstall-disabled", disabled, [{ op: "uninstall", skillId: "skill-report-writer" }, list]);
rec(
  "uninstall-pack",
  {
    ...lockAt(
      lockFile(
        lockEntry(
          "big-pack",
          {
            "SKILL.md": skillMd("Big Pack", "A pack."),
            "skills/big-pack-one/SKILL.md": skillMd("big-pack-one", "One."),
          },
          { folders: ["big-pack-one"] },
        ),
      ),
    ),
    ...bothCopies("big-pack", { "SKILL.md": skillMd("Big Pack", "A pack.") }),
    ...bothCopies("big-pack-one", { "SKILL.md": skillMd("big-pack-one", "One.") }),
  },
  [{ op: "uninstall", skillId: "skill-big-pack" }, list],
);
rec(
  "uninstall-copy-missing",
  { ...lockAt(lockFile(lockEntry("report-writer", SF))), ...copyFiles(".agents/skills/report-writer", SF) },
  [{ op: "uninstall", skillId: "skill-report-writer" }, list],
);

// setEnabled
const off = (skillId = "skill-report-writer") => ({ op: "setEnabled", skillId, enabled: false });
const on = (skillId = "skill-report-writer") => ({ op: "setEnabled", skillId, enabled: true });
rec("disable-then-enable", installed, [off(), list, { op: "chatTags" }, on(), list]);
rec("disable-modified-refused", modifiedCopies, [off(), list]);
rec(
  "disable-needs-repair-refused",
  { ...lockAt(lockFile(lockEntry("report-writer", SF))), ...copyFiles(".agents/skills/report-writer", SF) },
  [off()],
);
rec("disable-not-found", installed, [off("skill-missing"), on("skill-missing")]);
rec(
  "enable-already-enabled-keeps-lock-text",
  {
    ...installed,
    ...lockAt(`{"version":1,"skills":{"skill-report-writer":${JSON.stringify(lockEntry("report-writer", SF))}}}`),
  },
  [on()],
);
rec("disable-already-disabled", disabled, [off(), list]);
rec("enable-from-stash", disabled, [on(), list]);
rec(
  "enable-provider-folder-occupied",
  { ...disabled, ...copyFiles(".claude/skills/report-writer", { "SKILL.md": "mine\n" }) },
  [on()],
);
rec("enable-needs-repair", lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))), [on()]);
rec(
  "enable-entry-with-enabled-true-key",
  { ...installed, ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: true }))) },
  [off(), on()],
);
rec(
  "enable-keeps-executable",
  {
    ...lockAt(lockFile(lockEntry("report-writer", SF, { enabled: false }))),
    "ws/.codebot/skills-disabled/report-writer/SKILL.md": SF["SKILL.md"],
    "ws/.codebot/skills-disabled/report-writer/scripts/run.sh": { b64: b64(encoder.encode("echo run\n")), exec: true },
  },
  [on(), list],
);
rec(
  "disable-pack",
  {
    ...lockAt(
      lockFile(
        lockEntry(
          "big-pack",
          {
            "SKILL.md": skillMd("Big Pack", "A pack."),
            "skills/big-pack-one/SKILL.md": skillMd("big-pack-one", "One."),
          },
          { folders: ["big-pack-one"] },
        ),
      ),
    ),
    ...bothCopies("big-pack", { "SKILL.md": skillMd("Big Pack", "A pack.") }),
    ...bothCopies("big-pack-one", { "SKILL.md": skillMd("big-pack-one", "One.") }),
  },
  [off("skill-big-pack"), list, on("skill-big-pack"), list],
);
rec(
  "disable-stash-replaced",
  { ...installed, ...copyFiles(".codebot/skills-disabled/report-writer", { "old.txt": "stale\n" }) },
  [off(), list],
);

// chat tags
const managed = (slug: string) => ({
  [`ws/.claude/skills/${slug}/SKILL.md`]: `---\nname: ${slug}\ndescription: Managed ${slug}.\n---\n`,
  [`ws/.claude/skills/${slug}/.codebot-managed.json`]: `${JSON.stringify({ managedBy: "codebot", slug, version: 1 })}\n`,
});
rec(
  "chat-tags",
  {
    ...installed,
    ...managed("codebot-site-hosting"),
    "ws/.claude/skills/folder-skill/SKILL.md": skillMd("Folder Skill", "From a folder."),
    "ws/.gemini/skills/not-read/SKILL.md": skillMd("Not Read", "Wrong folder."),
    "ws/.claude/skills/broken/notes.md": "no skill file\n",
    "home/.agents/skills/home-skill/SKILL.md": skillMd("home-skill", "From home."),
    "home/.agents/skills/folder-skill/SKILL.md": skillMd("folder-skill", "Home copy of a workspace skill."),
    "home/.agents/skills/broken/SKILL.md": skillMd("broken", "Home skill with a broken workspace twin."),
  },
  [{ op: "chatTags" }, { op: "chatTags", problems: true }, list],
);
rec(
  "chat-tags-disabled-hidden",
  { ...disabled, "home/.agents/skills/report-writer/SKILL.md": skillMd("report-writer", "Home twin.") },
  [{ op: "chatTags" }],
);
rec("chat-tags-no-workspace", { "home/.agents/skills/home-skill/SKILL.md": skillMd("home-skill", "From home.") }, [
  { op: "chatTags" },
]);

// ---- library cases (TS path and Rust path compared, not recorded) -------------------------------------------------
const LIB_A = zipOf({ "SKILL.md": skillMd("Alpha Skill", "First."), "a.md": "a\n" });
const LIB_A2 = zipOf({ "SKILL.md": skillMd("Alpha Skill", "First, revised."), "a.md": "a2\n" });
const LIB_B = zipOf({ "SKILL.md": skillMd("Beta Skill", "Second.") });
const LIB_CLASH = zipOf({ "SKILL.md": skillMd("alpha skill", "Same slug, other name.") });
const libraryCases: Array<{ name: string; params: P }> = [
  {
    name: "library-bundles",
    params: {
      files: { "ws/keep.txt": "x" },
      ops: [
        { op: "list" },
        { op: "create", b64: b64(LIB_A) },
        { op: "get", id: "$1" },
        { op: "get", id: "$1", revision: 1 },
        { op: "get", id: "$1", revision: 2 },
        { op: "get", id: "$1", revision: 1.5 },
        { op: "get", id: "$1", revision: 0 },
        { op: "revisions", id: "$1" },
        { op: "bundle", id: "$1", revision: 1 },
        { op: "bundle", id: "$1", revision: 1.5 },
        { op: "bundle", id: "bad-id", revision: 1.5 },
        { op: "revise", id: "$1", expected: 1, b64: b64(LIB_A2) },
        { op: "revise", id: "$1", expected: 1, b64: b64(LIB_A2) },
        { op: "revise", id: "$1", expected: 2.5, b64: b64(LIB_A2) },
        { op: "revise", id: "$1", expected: 2, b64: b64(LIB_B) },
        { op: "create", b64: b64(LIB_A) },
        { op: "create", b64: b64(LIB_CLASH) },
        { op: "create", b64: b64(zipOf({ "SKILL.md": skillMd("codebot-data", "Managed name.") })) },
        { op: "create", b64: b64(LIB_B) },
        { op: "list" },
        { op: "withdraw", id: "$1", revision: 2 },
        { op: "revisions", id: "$1" },
        { op: "withdraw", id: "$1", revision: 1 },
        { op: "get", id: "$1" },
        { op: "withdraw", id: "$2", revision: 9 },
        { op: "list" },
      ],
    },
  },
  {
    name: "library-sources",
    params: {
      sourceZips: true,
      files: {
        "ws/skills/src/SKILL.md": skillMd("Source Skill", "Made from a folder."),
        "ws/skills/src/scripts/go.sh": { b64: b64(encoder.encode("echo go\n")), exec: true },
        "ws/skills/quoted/SKILL.md": skillMd("Quoted Skill", "Needs: quotes"),
        "ws/skills/no-skill-file/readme.md": "x\n",
        "ws/file.md": "x\n",
      },
      ops: [
        { op: "createSource", source: "skills/src" },
        { op: "createSource", source: "skills/quoted" },
        { op: "createSource", source: "skills/src", agent: "agent-missing" },
        { op: "createSource", source: "../outside" },
        { op: "createSource", source: "/absolute" },
        { op: "createSource", source: "skills\\src" },
        { op: "createSource", source: "skills/missing" },
        { op: "createSource", source: "file.md" },
        { op: "createSource", source: "skills/no-skill-file" },
        { op: "reviseSource", id: "$1", expected: 1, source: "skills/src" },
        { op: "reviseSource", id: "$1", expected: 1, source: "skills/src", agent: "agent-missing" },
        { op: "reviseSource", id: "$1", expected: 2, source: "skills/src", agent: "agent-missing" },
        { op: "reviseSource", id: "$1", expected: 2, source: "skills/quoted" },
        { op: "get", id: "$2" },
        { op: "list" },
      ],
    },
  },
  {
    name: "library-unreadable",
    params: {
      files: {
        [`library/${LOCAL}/1/bundle.zip`]: "not a zip",
        "library/local-skill-00000000-0000-4000-8000-000000000002/1/bundle.zip": { b64: b64(LIB_B) },
        "library/not-a-skill/1/bundle.zip": "x",
      },
      ops: [{ op: "list" }, { op: "get", id: LOCAL }, { op: "revisions", id: LOCAL }],
    },
  },
];

// ---- fixtures ---------------------------------------------------------------------------------------------------------------
function load(): Fixture[] {
  if (!existsSync(fixtureDir)) return [];
  return readdirSync(fixtureDir)
    .filter((file) => file.startsWith(PREFIX) && file.endsWith(".json"))
    .sort()
    .map((file) => JSON.parse(readFileSync(join(fixtureDir, file), "utf8")) as Fixture);
}

const outcome = async (params: P) => {
  const { results, tree: files } = await runSkills(params, noRust);
  return JSON.parse(JSON.stringify({ results, tree: files }));
};

describe("skill lock write fixtures", () => {
  if (process.env.SERVICES_WRITE_FIXTURES === "1") {
    it("writes the fixtures", async () => {
      mkdirSync(fixtureDir, { recursive: true });
      for (const file of readdirSync(fixtureDir)) if (file.startsWith(PREFIX)) rmSync(join(fixtureDir, file));
      for (const [index, entry] of recorded.entries()) {
        const fixture: Fixture = {
          format: 1,
          name: entry.name,
          source: "recorded",
          method: METHOD,
          params: entry.params,
          events: [],
          outcome: { result: await outcome(entry.params) },
        };
        const file = `${PREFIX}${String(index + 1).padStart(3, "0")}-${entry.name}.json`;
        writeFileSync(join(fixtureDir, file), `${JSON.stringify(fixture)}\n`);
      }
    }, 600_000);
    return;
  }

  it("has a fixture for every case", () => {
    expect(load().map((fixture) => fixture.name)).toEqual(recorded.map((entry) => entry.name));
  });

  it("recorded fixtures match what the TypeScript code does now", async () => {
    const problems: string[] = [];
    for (const fixture of load()) {
      const now = await outcome(fixture.params);
      if (canonical(now) !== canonical(fixture.outcome.result))
        problems.push(`${fixture.name}: got ${JSON.stringify(now).slice(0, 600)}`);
    }
    expect(problems).toEqual([]);
  }, 600_000);
});

// ---- the call sites with a fake connection ------------------------------------------------------------------------------
type Request = (method: string, params?: unknown, options?: unknown) => Promise<unknown>;
const fakeSource =
  (request: Request): ServicesSource =>
  async () =>
    ({ request }) as unknown as ServicesRpc;

describe("skill call sites and the services source", () => {
  it("leaves the flag off by default and does not load the bridge", async () => {
    await expect(rustServicesClient({})).resolves.toBeUndefined();
  });

  it("runs the TypeScript code when Rust is not ready or lacks the method", async () => {
    const params = recorded.find((entry) => entry.name === "disable-then-enable")?.params as P;
    const typescript = await runSkills(params, noRust);
    for (const error of [
      new RustBridgeUnavailableError("The Rust sidecar is not ready (stopped)."),
      new RustBridgeRpcError(-32601, "Unknown method."),
    ]) {
      const calls: string[] = [];
      const viaFallback = await runSkills(
        params,
        fakeSource((method) => {
          calls.push(method);
          return Promise.reject(error);
        }),
      );
      expect(canonical(viaFallback)).toBe(canonical(typescript));
      expect(calls).toContain("services:skills.setEnabled");
    }
  });

  it("surfaces a Rust failure with its text and does not run the TypeScript code", async () => {
    const run = await runSkills(
      { provider: "claude", files: installed, ops: [off(), { op: "uninstall", skillId: "skill-report-writer" }] },
      fakeSource(() => Promise.reject(new RustBridgeRpcError(-32000, "Skill not found."))),
    );
    expect(run.results).toEqual([{ error: "Skill not found." }, { error: "Skill not found." }]);
    expect(run.tree["ws/.claude/skills/report-writer/SKILL.md"]).toBe(SF["SKILL.md"]);
    expect(run.tree["ws/.codebot/skills-disabled/"]).toBeUndefined();
  });

  it("sends the real folders, the detail and the bundle, and keeps the receipt and refresh in TypeScript", async () => {
    const calls: Array<[string, P, unknown]> = [];
    const op = install("skill-report-writer", SF, { versionId: "v1", description: "Writes." });
    const run = await runSkills(
      { provider: "claude", files: ws, ops: [op] },
      fakeSource((method, params, options) => {
        calls.push([method, params as P, options]);
        return Promise.resolve({ skill: { skillId: "skill-report-writer", name: "From Rust" }, receiptId: "r-1" });
      }),
    );
    expect(run.results).toEqual([{ ok: { skillId: "skill-report-writer", name: "From Rust" } }]);
    expect(run.receipts).toEqual(["skill-report-writer"]);
    const [method, params, options] = calls[0] ?? [];
    expect(method).toBe("services:skills.install");
    expect(params?.workspace).toMatch(/svcw-fixture-.*[/\\]ws$/u);
    expect(params?.libraryRoot).toMatch(/svcw-fixture-.*[/\\]library$/u);
    expect(params?.limit).toBe(32);
    expect(params?.replaceModified).toBe(false);
    expect(params?.detail).toEqual({ ...op.detail, versionId: "v1", description: "Writes." });
    expect(params?.bundle).toBe(op.b64);
    expect(options).toEqual({ timeoutMs: 120_000 });
  });
});

// ---- the call sites with the real Rust code ----------------------------------------------------------------------------
/** Where two canonical texts first differ, with some text around it on both sides; undefined when they are equal. */
function differenceOf(typescript: string, rust: string): string | undefined {
  if (typescript === rust) return undefined;
  let at = 0;
  while (at < typescript.length && typescript[at] === rust[at]) at += 1;
  const near = (text: string) => text.slice(Math.max(0, at - 300), at + 300);
  return `first difference at ${at}\n  typescript …${near(typescript)}…\n  rust       …${near(rust)}…`;
}

describe.skipIf(!servicesProbeBinary || process.env.SERVICES_WRITE_FIXTURES === "1")(
  "skill call sites with the Rust services (services-probe)",
  () => {
    let probe: ServicesProbe | undefined;
    const rust: ServicesSource = async () => probe as unknown as ServicesRpc;
    const confirming: ServicesSource = async () =>
      ({
        request: (method: string, params?: Record<string, unknown>) =>
          (probe as ServicesProbe).request(method, { ...params, acceptUpdate: true }),
        onEvent: (listener: RustEventListener) => (probe as ServicesProbe).onEvent(listener),
      }) as unknown as ServicesRpc;
    beforeAll(() => {
      probe = new ServicesProbe(servicesProbeBinary as string);
    });
    afterAll(() => probe?.stop());

    it("gives the same results, files, modes and receipts as the TypeScript path", async () => {
      const problems: string[] = [];
      for (const entry of recorded) {
        const typescript = await runSkills(entry.params, noRust, true);
        const viaRust = await runSkills(entry.params, confirming, true);
        const difference = differenceOf(canonical(typescript), canonical(viaRust));
        if (difference) problems.push(`${entry.name}: ${difference}`);
      }
      expect(problems).toEqual([]);
    }, 600_000);

    it("runs the local skill library the same way", async () => {
      const problems: string[] = [];
      for (const entry of libraryCases) {
        const typescript = await runLibrary(entry.params, noRust);
        const viaRust = await runLibrary(entry.params, rust);
        const difference = differenceOf(canonical(typescript), canonical(viaRust));
        if (difference) problems.push(`${entry.name}: ${difference}`);
      }
      expect(problems).toEqual([]);
    }, 600_000);
  },
);
