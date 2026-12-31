// biome-ignore-all lint: fixture recorder script, run by hand with bun; it feeds loose JSON to the code under test.
// Records tests/fixtures/engine-ports.json: the answers that the TypeScript app gives to the engine ports that
// AGENT-ENGINES answers in the Rust host (`crates/agent-host/src/engine_routes/`), from the REAL module functions:
// `workspace-sandbox.ts` (`workspace.*`, `workspaceSandbox.codexSandboxMode`), `lock/lock-level.ts` (`lockLevel.*`),
// `lock/folder-lock.ts` (`folderLock.*`), `workspace-instructions.ts` (`workspaceInstructions.*`), `tool-catalog.ts`
// (`toolCatalog.*`), the `developer.context` inputs of `developerInstructions` (as `record-thread-start.ts` gives them),
// and the option callbacks that `agent-service.ts` gives the thread lifecycle when the app sets no value
// (`options.*`: reply rule, working style, response style, Vault items, `asksFirst`).
//
// The recorder makes a folder tree in a new temporary folder (`$ROOT`), runs each case in order (the folder checks
// first, as the thread lifecycle does) and writes each answer or error. The Rust test (`tests/engine_ports.rs`) makes
// the same tree, gives the host the same channel folders (in its database) and sends each case to the host's port
// table. No project sets a project context (the Rust host has no source yet), as in an app without projects.
//
// Run from the repo root:  $OBC/tools/heavy.sh bun crates/agent-host/tools/record-engine-ports.ts
import { mkdirSync, mkdtempSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Effect, Result } from "effect";

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "..", "tests", "fixtures");
mkdirSync(out, { recursive: true });

const SRC = "../../../src/backend";
const sandbox = await import(`${SRC}/agent/workspace-sandbox`);
const lockLevel = await import(`${SRC}/lock/lock-level`);
const folderLock = await import(`${SRC}/lock/folder-lock`);
const lockPrompt = await import(`${SRC}/lock/lock-prompt`);
const instructions = await import(`${SRC}/agent/workspace-instructions`);
const catalog = await import(`${SRC}/agent/tool-catalog`);
const { browserAllowed } = await import(`${SRC}/agent/browser-gate`);
const { toolHiddenByAdvancedFeature } = await import(`${SRC}/agent/advanced-feature-gate`);
const { automationRunCommand, automationRoot } = await import(`${SRC}/automation-command`);
const { agentReplyRule } = await import(`${SRC}/agent/reply-rule`);
const { NO_APPROVAL_AUTOMATION } = await import(`${SRC}/agent/approval-automation`);
const { effectiveWorkingStyle } = await import("../../../packages/contracts/src/ipc-working-style");
const { DEFAULT_RESPONSE_STYLE } = await import("../../../packages/contracts/src/ipc-host-personality");

const ROOT = realpathSync(mkdtempSync(join(tmpdir(), "codebot-engine-ports-")));
const DATA = join(ROOT, "data");
const SHARED = join(ROOT, "shared");

type Entry =
  | { kind: "dir"; path: string }
  | { kind: "file"; path: string; text: string }
  | { kind: "link"; path: string; target: string };

const big = "x".repeat(70_000);
const tree: Entry[] = [
  { kind: "dir", path: "data" },
  { kind: "dir", path: "shared" },
  { kind: "dir", path: "ws1" },
  { kind: "file", path: "ws1/AGENTS.md", text: "  Use tabs.\n\n" },
  { kind: "dir", path: "ws1/secret" },
  { kind: "dir", path: "extra" },
  { kind: "dir", path: "chan" },
  { kind: "file", path: "file.txt", text: "not a folder" },
  { kind: "dir", path: "ws2" },
  { kind: "file", path: "ws2/notes.md", text: "Read me." },
  { kind: "link", path: "ws2/CLAUDE.md", target: "notes.md" },
  { kind: "dir", path: "ws3" },
  { kind: "file", path: "ws3/AGENTS.md", text: big },
  { kind: "dir", path: "ws4" },
  { kind: "dir", path: "outside" },
  { kind: "file", path: "outside/AGENTS.md", text: "Outside." },
  { kind: "link", path: "ws4/AGENTS.md", target: "../outside/AGENTS.md" },
];
for (const entry of tree) {
  const path = join(ROOT, entry.path);
  if (entry.kind === "dir") mkdirSync(path, { recursive: true });
  else if (entry.kind === "file") writeFileSync(path, entry.text);
  else symlinkSync(entry.target, path);
}

const at = (path: string) => join(ROOT, path);
// The channel folders of each agent (`ChannelStore.memberFolders`); the Rust test stores them as channel rows.
const channelFolders: Record<string, string[]> = {
  "agent-2": [at("chan"), at("extra")],
  "agent-3": [at("missing-chan")],
};
sandbox.setChannelFolderSource((agentId: string) => channelFolders[agentId] ?? []);

const agents: any[] = [
  {
    id: "agent-1",
    provider: "codex",
    access: "workspace",
    workspacePath: at("ws1"),
    additionalFolders: [at("extra"), at("missing"), at("extra"), at("file.txt")],
    excludedFolders: [at("ws1/secret")],
  },
  {
    id: "agent-2",
    provider: "claude",
    access: "full",
    workspacePath: at("ws2"),
    additionalFolders: [],
    excludedFolders: [at("ws2")],
  },
  { id: "agent-3", provider: "codex", access: "workspace", workspacePath: at("ws3") },
  { id: "agent-4", provider: "opencode", workspacePath: at("ws4"), additionalFolders: [at("chan")] },
];

type Case = { scope: string; port: string; args: any[]; answer?: any; error?: string };
const cases: Case[] = [];

function record(scope: string, port: string, args: any[], run: () => any) {
  try {
    cases.push({ scope, port, args, answer: run() ?? null });
  } catch (error) {
    cases.push({ scope, port, args, error: error instanceof Error ? error.message : String(error) });
  }
}

async function recordEffect(scope: string, port: string, args: any[], run: () => Effect.Effect<any, any>) {
  const result = await Effect.runPromise(Effect.result(run()));
  if (Result.isSuccess(result)) cases.push({ scope, port, args, answer: result.success ?? null });
  else cases.push({ scope, port, args, error: String((result.failure as any)?.message ?? result.failure) });
}

function developerContext(agent: any) {
  const folders = sandbox.existingAgentFolders(agent);
  return {
    platform: process.platform,
    browserAllowed: browserAllowed(),
    missingTools: catalog.BUILTIN_TOOL_CATALOG.filter(
      (entry: any) =>
        entry.namespace === "codebot" &&
        toolHiddenByAdvancedFeature(entry.tool === "await_event" ? "create_routine" : entry.tool),
    ).map((entry: any) => entry.tool),
    project: null,
    folders,
    excluded: sandbox.workspaceExcludedFolders(agent),
    lockLines: lockPrompt.lockInstructions(agent, folders),
    automationCommand: automationRunCommand({
      root: automationRoot(DATA),
      agentId: agent.id,
      routineId: "<routineId>",
      payload: "<what happened>",
      waitId: "<waitId>",
      platform: process.platform,
    }),
    workspaceSkillPath: join(agent.workspacePath, ".agents", "skills", "<name>", "SKILL.md"),
  };
}

for (const agent of agents) {
  // The thread lifecycle checks the folders before it reads them.
  await recordEffect("threads", "workspace.checkAgentFolders", [agent], () => sandbox.checkAgentFolders(agent));
  record("threads", "workspace.existingAgentFolders", [agent], () => sandbox.existingAgentFolders(agent));
  record("threads", "workspace.workspaceWritableRoots", [agent, SHARED], () =>
    sandbox.workspaceWritableRoots(agent, SHARED),
  );
  record("drain", "workspace.workspaceWritableRoots", [agent, SHARED], () =>
    sandbox.workspaceWritableRoots(agent, SHARED),
  );
  record("threads", "workspace.workspaceExcludedFolders", [agent], () => sandbox.workspaceExcludedFolders(agent));
  record("threads", "workspace.codexSandboxMode", [agent], () => sandbox.codexSandboxMode(agent));
  record("turns", "workspaceSandbox.codexSandboxMode", [agent], () => sandbox.codexSandboxMode(agent));
  for (const asksFirst of [true, false])
    record("threads", "workspace.codexApprovalPolicy", [agent, asksFirst], () =>
      sandbox.codexApprovalPolicy(agent, asksFirst),
    );
  record("threads", "workspace.codexSandboxConfig", [agent, SHARED], () => sandbox.codexSandboxConfig(agent, SHARED));
  record("drain", "workspace.codexSandboxPolicy", [agent, SHARED], () => sandbox.codexSandboxPolicy(agent, SHARED));
  record("threads", "workspace.agentWorkingDirectory", [agent], () => sandbox.agentWorkingDirectory(agent));
  record("drain", "workspace.agentWorkingDirectory", [agent], () => sandbox.agentWorkingDirectory(agent));
  record("threads", "lockLevel.lockEnforced", [agent], () => lockLevel.lockEnforced(agent));
  record("threads", "lockLevel.agentLockLevel", [agent], () => lockLevel.agentLockLevel(agent));
  record("threads", "folderLock.agentFolderLock", [agent, SHARED], () => folderLock.agentFolderLock(agent, SHARED));
  record("threads", "folderLock.folderLockParam", [agent, SHARED], () => folderLock.folderLockParam(agent, SHARED));
  record("threads", "developer.context", [agent], () => developerContext(agent));
  // `agentReplyRule(agentId, options.replyRule?.())` and the other option callbacks of an app with no value set.
  record("threads", "options.replyRule", [agent.id], () => agentReplyRule(agent.id, undefined));
  record("threads", "options.asksFirst", [agent.id], () => !NO_APPROVAL_AUTOMATION.autoApproves(agent.id));
  record("threads", "options.vaultItems", [agent.id], () => ({ available: false, cards: false, contacts: false }));
  await recordEffect(
    "threads",
    "workspaceInstructions.promptInstructionsFile",
    [agent.workspacePath, ["AGENTS.md"]],
    () => instructions.promptInstructionsFile(agent.workspacePath, ["AGENTS.md"]),
  );
  await recordEffect(
    "threads",
    "workspaceInstructions.promptInstructionsFile",
    [agent.workspacePath, ["CLAUDE.md"]],
    () => instructions.promptInstructionsFile(agent.workspacePath, ["CLAUDE.md"]),
  );
  await recordEffect("threads", "workspaceInstructions.missingInstructionFileNames", [agent.workspacePath], () =>
    instructions.missingInstructionFileNames(agent.workspacePath),
  );
}
// A folder that went away after the check: the check of the folders runs again and sees it gone.
await recordEffect("threads", "workspaceInstructions.promptInstructionsFile", [at("nowhere"), ["AGENTS.md"]], () =>
  instructions.promptInstructionsFile(at("nowhere"), ["AGENTS.md"]),
);
record("threads", "options.workingStyle", [], () => effectiveWorkingStyle(undefined));
record("threads", "options.responseStyle", [], () => DEFAULT_RESPONSE_STYLE);
for (const provider of ["codex", "claude", "kimi", "antigravity", "opencode", "grok"]) {
  record("threads", "toolCatalog.visibleDynamicTools", [provider], () => catalog.visibleDynamicTools(provider));
  record("threads", "toolCatalog.toolCatalogNames", [provider], () => catalog.toolCatalogNames(provider));
}

// Paths start with `$ROOT` (the real path of the temporary folder).
const text = JSON.stringify({ platform: process.platform, channelFolders, cases }, null, 1).replaceAll(ROOT, "$ROOT");
writeFileSync(join(out, "engine-ports.json"), `${text}\n`);
console.log(`engine-ports.json: ${cases.length} cases`);
