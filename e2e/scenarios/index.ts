import { randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import { request as httpRequest, type IncomingMessage } from "node:http";
import { request as httpsRequest } from "node:https";
import { join } from "node:path";
import {
  type Conversation,
  call,
  conversation,
  type Message,
  normalizeReply,
  replies,
  sendAndWait,
  waitForReply,
} from "../harness/codebot";
import { browserExecutables, rustSidecars } from "../harness/processes";
import {
  type Json,
  type Scenario,
  type ScenarioContext,
  type ScenarioReturn,
  Skipped,
  toJson,
  until,
} from "../harness/scenario";
import { TELEGRAM_CHAT_ID, TELEGRAM_TOKEN } from "../mocks/telegram";
import { LATER_TITLE, PAGE_MARKER, PAGE_TITLE } from "../mocks/web";
import { APP_WALK_SCENARIOS } from "./app-walk";
import { BOOT_SCENARIOS } from "./boot-main";
import { EVENT_MEMORY_SCENARIOS } from "./event-memory";
import { PORT_SCENARIOS } from "./ports";
import { PROVIDER_RESTART_SCENARIOS, PROVIDER_SCENARIOS } from "./providers";
import { QA_B_SCENARIOS } from "./qa-b";

export const FAKE_MODEL = "gpt-5.5";
const MEMORY_MARKER = "e2e-memory-5d1c";

interface AgentSummary {
  id: string;
  name: string;
  provider?: string;
  model?: string;
}

interface ServerSummary {
  id: string;
  name: string;
  kind: string;
  state: string;
  apiUrl: string | null;
  thisComputer?: true;
  active: boolean;
}

interface RoutineRun {
  id: string;
  status: string;
  error: string | null;
}

interface WorkflowRunDetail {
  run: { id: string; status: string; error: string | null };
  steps: Array<{ nodeId: string; status: string; output: string | null; error: string | null }>;
}

interface BrowserTab {
  id: string;
  title: string;
  url: string;
  loading: boolean;
  hosted?: true;
  shown?: true;
  sleeping?: true;
}

function messageList(snapshot: Conversation): Json[] {
  return snapshot.messages.map((message) => ({
    author: message.author,
    turnId: message.turnId ?? null,
    status: message.status,
    text: message.text.slice(0, 60),
  }));
}

function agentId(context: ScenarioContext): string {
  const id = context.state.get("agentId");
  if (!id) throw new Skipped("No agent: the agent scenario did not pass.");
  return id;
}

function flagOn(context: ScenarioContext, name: string): boolean {
  const value = context.profile.flags[name]?.trim().toLowerCase();
  return value !== undefined && value !== "" && value !== "0" && value !== "false" && value !== "off";
}

const boot: Scenario = {
  id: "boot",
  phase: "first",
  title: "App boots on a temp profile and finishes setup with the fake Codex",
  async run(context) {
    const info = await call<{ version?: string }>(context.page, "getAppInfo");
    await call(context.page, "saveSetup", { preferredProvider: "codex", preferredModel: FAKE_MODEL });
    const servers = await until(
      "the server of this computer is online",
      () => call<ServerSummary[]>(context.page, "servers.list"),
      (list) => list.some((server) => server.kind === "local" && server.state === "online"),
      60_000,
    );
    const windows = toJson(
      await context.app.evaluateMain(
        `require("electron").BrowserWindow.getAllWindows().map((window) => ({ opacity: window.getOpacity(), focused: window.isFocused() }))`,
      ),
    );
    return {
      outcome: {
        setupSaved: true,
        localServerOnline: servers.some((server) => server.kind === "local" && server.state === "online"),
      },
      evidence: {
        windows,
        pageErrorCount: context.app.pageErrors.length,
        appVersion: typeof info.version === "string" ? info.version : null,
        sidecarsAtBoot: rustSidecars(context.app.tree()),
        pageErrors: context.app.pageErrors.slice(0, 5),
      },
    };
  },
};

const agent: Scenario = {
  id: "agent",
  phase: "first",
  title: "Create an agent on the fake Codex",
  async run(context) {
    const created = await call<AgentSummary>(context.page, "agent.createAgent", {
      name: "E2E Agent",
      description: "Created by the end-to-end harness.",
      avatarSeed: "e2e-agent",
      avatarHue: null,
      initialMessage: "Hello from the end-to-end harness.",
      provider: "codex",
      model: FAKE_MODEL,
    });
    context.state.set("agentId", created.id);
    const listed = await call<AgentSummary[]>(context.page, "agent.listAgents");
    const first = await waitForReply(context.page, created.id, new Set(), "E2E reply:", Date.now(), 90_000);
    return {
      outcome: {
        created: typeof created.id === "string" && created.id.length > 0,
        listed: listed.some((entry) => entry.id === created.id),
        provider: created.provider ?? null,
        model: created.model ?? null,
        firstReply: first.reply.status,
      },
      evidence: { agentId: created.id, agents: listed.length, firstReplyMs: first.ms },
    };
  },
};

interface ExplorerEntry {
  name: string;
  path: string;
  kind: string;
  size: number;
}

const explorer: Scenario = {
  id: "explorer",
  phase: "first",
  title: "File explorer in the agent folder: roots, create, list, read",
  async run(context) {
    const id = agentId(context);
    const scope = { agentId: id };
    const roots = await call<{ roots: Array<{ path: string; name: string }> }>(context.page, "explorer.roots", scope);
    const root = roots.roots[0];
    if (!root) throw new Error("The agent has no explorer root.");
    const created = await call<ExplorerEntry>(context.page, "explorer.create", {
      scope,
      parent: root.path,
      name: "e2e-note.txt",
      kind: "file",
    });
    const listed = await call<{ entries: ExplorerEntry[] }>(context.page, "explorer.list", { scope, path: root.path });
    const file = await call<{ kind: string; size: number; name: string }>(context.page, "explorer.read", {
      scope,
      path: created.path,
    });
    return {
      outcome: {
        roots: roots.roots.length,
        created: created.name === "e2e-note.txt" && created.kind === "file",
        listed: listed.entries.some((entry) => entry.name === "e2e-note.txt"),
        readKind: file.kind,
        readSize: file.size,
      },
      evidence: { root: root.path },
    };
  },
};

interface SkillDetail {
  id: string;
  name: string;
  files: string[];
  instructions: string;
}

const SKILL_MARKER = "e2e-skill-3b7e";

const skills: Scenario = {
  id: "skills",
  phase: "first",
  title: "Local skill library from an agent folder (services, catalog archive check) and the custom agent store",
  async run(context) {
    const id = agentId(context);
    const roots = await call<{ roots: Array<{ path: string; name: string }> }>(context.page, "explorer.roots", {
      agentId: id,
    });
    const root = roots.roots[0];
    if (!root) throw new Error("The agent has no folder.");
    const folder = join(root.path, "e2e-skill");
    await mkdir(folder, { recursive: true });
    await writeFile(
      join(folder, "SKILL.md"),
      `---\nname: E2E skill\ndescription: A skill made by the end-to-end harness.\n---\nSay hello. ${SKILL_MARKER}\n`,
    );
    const created = await call<SkillDetail>(context.page, "skills.localCreate", {
      agentId: id,
      sourcePath: "e2e-skill",
    });
    const listed = await call<SkillDetail[]>(context.page, "skills.localList");
    const read = await call<SkillDetail>(context.page, "skills.localGet", { skillId: created.id });
    const customAgents = await call<Json[]>(context.page, "customAgents.list");
    return {
      outcome: {
        created: created.name === "E2E skill",
        files: created.files.join(","),
        listed: listed.some((skill) => skill.id === created.id),
        instructionsRead: read.instructions.includes(SKILL_MARKER),
        customAgents: Array.isArray(customAgents) ? customAgents.length : -1,
      },
      evidence: { skillId: created.id },
    };
  },
};

const turn: Scenario = {
  id: "turn",
  phase: "first",
  title: "One chat turn end to end through the fake provider",
  async run(context) {
    const id = agentId(context);
    const { reply, snapshot, ms } = await sendAndWait(
      context.page,
      id,
      "Hello from the end-to-end harness.",
      "E2E reply:",
      90_000,
    );
    return {
      outcome: {
        replied: true,
        replyStatus: reply.status,
        replyText: normalizeReply(reply.text),
        userMessages: snapshot.messages.filter((message) => message.author === "user").length,
        activeTurnCleared: snapshot.activeTurnId === null,
      },
      evidence: {
        ms,
        threadId: snapshot.threadId,
        replyAuthor: reply.author,
        messages: messageList(snapshot),
      },
    };
  },
};

interface ToolSummary {
  success: boolean;
  error: string | null;
  sawMarker: boolean;
  text: string;
}

type ToolSummaries = Partial<
  Record<"remember" | "createTable" | "insertRow" | "queryRow" | "browserOpen", ToolSummary>
>;

interface MemoryText {
  text: string;
}

const NO_MEMORIES: MemoryText[] = [];

interface DirectResult {
  [key: string]: Json;
  ok: boolean;
}

const tools: Scenario = {
  id: "tools",
  phase: "first",
  title: "Memory, data and browser tools inside one turn (local mock page)",
  async run(context) {
    const id = agentId(context);
    const before = context.mocks.web.requests.length;
    const prompt = `Use the tools. [tools marker=${MEMORY_MARKER} url=${context.mocks.web.pageUrl} page=${PAGE_MARKER}]`;
    const { reply, ms } = await sendAndWait(context.page, id, prompt, "E2E tools ", 150_000);
    const summary: ToolSummaries = JSON.parse(reply.text.slice(reply.text.indexOf("E2E tools ") + "E2E tools ".length));
    const memories = await until(
      "the remembered memory is saved",
      () => call<MemoryText[]>(context.page, "agent.listMemories", id),
      (list) => list.some((memory) => memory.text.includes(MEMORY_MARKER)),
      15_000,
    ).catch(() => NO_MEMORIES);
    const isNotice = (message: Message) => message.author === "system" && message.text.startsWith("Memory:");
    const notice = await until(
      "the memory notice is in the conversation",
      () => conversation(context.page, id),
      (snapshot) => snapshot.messages.some(isNotice),
      15_000,
    ).then(
      (snapshot) => snapshot.messages.find(isNotice) ?? null,
      () => null,
    );
    const tables = await call<Array<{ name: string; rowCount: number | null }>>(context.page, "agent.listTables");
    const table = tables.find((entry) => entry.name === "e2e_items");
    const pageRequests = context.mocks.web.requests.slice(before).filter((line) => line.includes("/page"));
    const outcome = {
      remember: summary.remember?.success ?? false,
      memorySaved: memories.some((memory) => memory.text.includes(MEMORY_MARKER)),
      memoryNotice: notice !== null,
      createTable: summary.createTable?.success ?? false,
      insertRow: summary.insertRow?.success ?? false,
      queryRow: (summary.queryRow?.success ?? false) && (summary.queryRow?.sawMarker ?? false),
      tableListed: table !== undefined,
      tableRows: table?.rowCount ?? null,
      browserOpen: summary.browserOpen?.success ?? false,
      browserSawPage: summary.browserOpen?.sawMarker ?? false,
      mockPageFetched: pageRequests.length > 0,
    };
    return {
      outcome,
      evidence: {
        ms,
        toolErrors: Object.fromEntries(
          Object.entries(summary)
            .filter(([, value]) => !value.success)
            .map(([key, value]) => [key, value.error ?? value.text.slice(0, 300)]),
        ),
        browserText: summary.browserOpen?.text.slice(0, 300) ?? null,
        pageRequests,
        memoryNotice: notice ? { text: notice.text.slice(0, 120), turnId: notice.turnId ?? null } : null,
        replyTurnId: reply.turnId ?? null,
      },
    };
  },
};

const routines: Scenario = {
  id: "routines",
  phase: "first",
  title: "Create a routine and run it now",
  async run(context) {
    const id = agentId(context);
    const routine = await call<{ id: string }>(context.page, "agent.createRoutine", {
      agentId: id,
      name: "E2E routine",
      instruction: "Say hello for the end-to-end routine.",
      active: false,
      timezone: "UTC",
      schedule: { kind: "daily", time: "03:00" },
    });
    const known = new Set((await conversation(context.page, id)).messages.map((message) => message.id));
    const started = await call<RoutineRun>(context.page, "agent.testRoutine", { agentId: id, routineId: routine.id });
    const runs = await until(
      "the routine run ends",
      () => call<RoutineRun[]>(context.page, "agent.listRoutineRuns", { agentId: id, routineId: routine.id }),
      (list) => list.some((run) => !["queued", "running"].includes(run.status)),
      120_000,
      500,
    );
    const finished = runs.find((run) => !["queued", "running"].includes(run.status));
    const snapshot = await conversation(context.page, id);
    const routineReplies = replies(snapshot).filter(
      (message) => !known.has(message.id) && message.text.includes("E2E reply:"),
    );
    return {
      outcome: {
        created: true,
        runStatus: finished?.status ?? null,
        runError: finished?.error ?? null,
        replyInConversation: routineReplies.length > 0,
      },
      evidence: { startedStatus: started.status, runs: runs.length },
    };
  },
};

const workflows: Scenario = {
  id: "workflows",
  phase: "first",
  title: "Create a workflow with an agent step and run it",
  async run(context) {
    const id = agentId(context);
    const graph: Json = {
      nodes: [
        { id: "brief", kind: "prompt", at: { x: 0, y: 0 }, fields: { text: "Notes for the end-to-end workflow." } },
        { id: "writer", kind: "agent", at: { x: 300, y: 0 }, fields: { agentId: id, task: "Write a short note." } },
      ],
      edges: [{ id: "brief-writer", from: "brief", to: "writer", type: "text" }],
      strokes: [],
    };
    const created = await call<{ summary: { id: string }; revision: number }>(context.page, "workflows.create", {
      title: "E2E workflow",
      graph,
    });
    const started = await call<WorkflowRunDetail>(context.page, "workflows.startRun", {
      workflowId: created.summary.id,
      requestId: crypto.randomUUID(),
    });
    const detail = await until(
      "the workflow run ends",
      () => call<WorkflowRunDetail>(context.page, "workflows.run", started.run.id),
      (value) => !["running", "stopping"].includes(value.run.status),
      150_000,
      500,
    );
    const writer = detail.steps.find((step) => step.nodeId === "writer");
    return {
      outcome: {
        created: true,
        runStatus: detail.run.status,
        writerStatus: writer?.status ?? null,
        writerReplied: (writer?.output ?? "").includes("E2E reply:"),
      },
      evidence: {
        writerOutput: (writer?.output ?? "").slice(0, 200),
        runError: detail.run.error,
        steps: detail.steps.map((step) => ({ node: step.nodeId, status: step.status, error: step.error })),
      },
    };
  },
};

const browser: Scenario = {
  id: "browser",
  phase: "first",
  title: "Browser panel opens a local page",
  async run(context) {
    const before = context.mocks.web.requests.length;
    const openedAt = Date.now();
    const tab = await call<BrowserTab>(context.page, "browser.open", { url: context.mocks.web.pageUrl, focus: false });
    let last: BrowserTab | null = null;
    const tabs = await until(
      "the tab shows the page title",
      () => call<BrowserTab[]>(context.page, "browser.listTabs"),
      (list) => {
        last = list.find((entry) => entry.id === tab.id) ?? null;
        return last?.title === PAGE_TITLE && !last.loading;
      },
      60_000,
      500,
    ).catch((error: unknown) => {
      const seen = last
        ? JSON.stringify({
            title: last.title,
            url: last.url,
            loading: last.loading,
            hosted: last.hosted ?? false,
            shown: last.shown ?? false,
            sleeping: last.sleeping ?? false,
          })
        : "the tab is not in the list";
      throw new Error(
        `The tab never showed the page title "${PAGE_TITLE}" within 60 s (the page was fetched: ${context.mocks.web.requests.slice(before).some((line) => line.includes("/page"))}). The tab: ${seen}. Browser: ${browserExecutables(context.app.tree()).join(", ") || "none headless"}`,
        { cause: error },
      );
    });
    const titleQuickly = Date.now() - openedAt < 10_000;
    const shown = tabs.find((entry) => entry.id === tab.id);
    const later = await call<BrowserTab>(context.page, "browser.open", {
      url: context.mocks.web.titleLaterUrl,
      focus: false,
    });
    let lastLater: BrowserTab | null = null;
    const laterTitle = await until(
      "the tab follows a title the page sets later",
      () => call<BrowserTab[]>(context.page, "browser.listTabs"),
      (list) => {
        lastLater = list.find((entry) => entry.id === later.id) ?? null;
        return lastLater?.title === LATER_TITLE;
      },
      15_000,
      250,
    )
      .then(() => true)
      .catch(() => false);
    const laterSeen = (): { title: string; url: string } | null =>
      lastLater ? { title: lastLater.title, url: lastLater.url } : null;
    await call(context.page, "browser.close", later.id);
    await call(context.page, "browser.close", tab.id);
    const after = await until(
      "the tab closes",
      () => call<BrowserTab[]>(context.page, "browser.listTabs"),
      (list) => !list.some((entry) => entry.id === tab.id || entry.id === later.id),
      20_000,
      300,
    );
    return {
      outcome: {
        opened: true,
        title: shown?.title ?? null,
        titleQuickly,
        laterTitle,
        closed: !after.some((entry) => entry.id === tab.id || entry.id === later.id),
        mockPageFetched: context.mocks.web.requests.slice(before).some((line) => line.includes("/page")),
      },
      evidence: {
        url: shown?.url ?? null,
        laterTab: laterSeen(),
        hosted: shown?.hosted ?? false,
        sidecars: rustSidecars(context.app.tree()),
        browsers: browserExecutables(context.app.tree()),
      },
    };
  },
};

interface DirectConnected {
  [key: string]: Json;
  ok: boolean;
  workspaceId: string;
}

interface MessagingConnectionView {
  [key: string]: Json;
  workspaceId: string;
}

interface MessagingOverviewView {
  connections: MessagingConnectionView[];
}

function telegramMethods(context: ScenarioContext, from: number): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const entry of context.mocks.telegram.calls.slice(from)) counts[entry.method] = (counts[entry.method] ?? 0) + 1;
  return counts;
}

const messaging: Scenario = {
  id: "messaging",
  phase: "first",
  title: "Messaging direct mode (Telegram) against the mock: probe, connect, a mention gets the agent's answer",
  async run(context): Promise<ScenarioReturn> {
    const mode = await call<{ available: boolean }>(context.page, "messaging.getDirectMode");
    const expected = flagOn(context, "CODEBOT_RUST_MESSAGING") && flagOn(context, "CODEBOT_RUST_CORE");
    const input = { platform: "telegram", botToken: TELEGRAM_TOKEN, place: String(TELEGRAM_CHAT_ID) };
    if (!mode.available) {
      const refusal = await call<DirectResult>(context.page, "messaging.probeDirect", input).catch(
        (error: unknown): DirectResult => ({
          ok: false,
          thrown: error instanceof Error ? error.message : String(error),
        }),
      );
      if (expected)
        throw new Error(`Direct mode is off although CODEBOT_RUST_MESSAGING is on: ${JSON.stringify(refusal)}`);
      if (refusal.ok !== false)
        throw new Error(`Direct mode is off, but a probe was answered: ${JSON.stringify(refusal)}`);
      return { outcome: { directModeMatchesFlags: true }, evidence: { available: false, refusal } };
    }
    if (!expected) throw new Error("Direct mode is on although CODEBOT_RUST_MESSAGING is off.");
    const telegram = context.mocks.telegram;
    const callsBefore = telegram.calls.length;
    const attemptsBefore = context.mocks.egress.attempts.length;
    const probe = await call<DirectResult>(context.page, "messaging.probeDirect", input);
    if (!probe.ok) throw new Error(`The direct probe against the Telegram mock failed: ${JSON.stringify(probe)}`);
    const connected = await call<DirectConnected>(context.page, "messaging.connectDirect", input);
    if (!connected.ok) throw new Error(`Direct connect against the Telegram mock failed: ${JSON.stringify(connected)}`);
    const orchestrator = await call<{ agentId: string }>(context.page, "messaging.addTelegramOrchestrator", {
      provider: "codex",
      model: "gpt-5.5",
    });
    const overview = await call<MessagingOverviewView>(context.page, "messaging.getTelegramOverview");
    const connection = overview.connections.find((entry) => entry.workspaceId === connected.workspaceId) ?? null;
    if (!connection) throw new Error(`The connected chat is not in the Telegram overview: ${JSON.stringify(overview)}`);
    const sentBefore = telegram.sent.length;
    const mentionId = telegram.queueMention("Hello from the Telegram mock.");
    const sent = await until(
      "the orchestrator's answer reaches the Telegram mock",
      () => Promise.resolve(telegram.sent.slice(sentBefore)),
      (texts) => texts.some((text) => text.includes("E2E reply")),
      120_000,
      500,
    ).catch((error: unknown) => {
      throw new Error(
        `No answer reached the Telegram mock within 120 s after a message that mentions the bot (message ${mentionId}). Mock calls since connect: ${JSON.stringify(telegramMethods(context, callsBefore))}. Sent: ${JSON.stringify(telegram.sent.slice(sentBefore)).slice(0, 300)}`,
        { cause: error },
      );
    });
    await call(context.page, "messaging.disconnectTelegramChat", { workspaceId: connected.workspaceId });
    const after = await call<MessagingOverviewView>(context.page, "messaging.getTelegramOverview");
    const realTelegram = context.mocks.egress.attempts
      .slice(attemptsBefore)
      .filter((attempt) => attempt.host === "api.telegram.org").length;
    if (realTelegram > 0)
      throw new Error(
        `The app tried to reach api.telegram.org ${realTelegram} times although the mock origin was set.`,
      );
    return {
      outcome: { directModeMatchesFlags: true },
      evidence: {
        probe,
        connected,
        orchestratorAgentId: orchestrator.agentId,
        connection,
        answer: sent.find((text) => text.includes("E2E reply"))?.slice(0, 200) ?? null,
        mockCalls: telegramMethods(context, callsBefore),
        afterDisconnect: after.connections.find((entry) => entry.workspaceId === connected.workspaceId) ?? null,
      },
    };
  },
};

interface HttpAnswer {
  status: number;
  keys: string;
  body: string;
}

const TEAM_PROTOCOL = { "CodeBot-Protocol-Version": "10" };

function jsonKeys(text: string): string {
  try {
    const value: Json = JSON.parse(text);
    return value !== null && typeof value === "object" && !Array.isArray(value)
      ? Object.keys(value).sort().join(",")
      : "";
  } catch {
    return "";
  }
}

function httpAnswer(url: string, headers: Record<string, string> = {}): Promise<HttpAnswer> {
  const target = new URL(url);
  return new Promise((resolve, reject) => {
    const onResponse = (response: IncomingMessage) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", (chunk: string) => {
        body += chunk;
      });
      response.on("end", () =>
        resolve({ status: response.statusCode ?? 0, keys: jsonKeys(body), body: body.slice(0, 300) }),
      );
    };
    const request =
      target.protocol === "https:"
        ? httpsRequest(target, { method: "GET", headers, rejectUnauthorized: false, timeout: 15_000 }, onResponse)
        : httpRequest(target, { method: "GET", headers, timeout: 15_000 }, onResponse);
    request.on("timeout", () => request.destroy(new Error("timeout")));
    request.on("error", reject);
    request.end();
  });
}

function failedAnswer(error: Error | string): HttpAnswer {
  return { status: -1, keys: "", body: error instanceof Error ? error.message : String(error) };
}

function serverLogLines(context: ScenarioContext, serverId: string, needle: string): string[] | null {
  const path = join(context.app.options.profileDir, "local-servers", serverId, "logs", "main", "main.log");
  if (!existsSync(path)) return null;
  return readFileSync(path, "utf8")
    .split("\n")
    .filter((line) => line.includes(needle))
    .map((line) => line.slice(0, 300));
}

const team: Scenario = {
  id: "team",
  phase: "first",
  title: "Team API requests against a local server on this computer",
  async run(context) {
    const created = await call<ServerSummary>(context.page, "localServers.create", "E2E team");
    try {
      const online = await until(
        "the new local server is online",
        () => call<ServerSummary[]>(context.page, "servers.list"),
        (list) => list.some((server) => server.id === created.id && server.state === "online"),
        150_000,
        500,
      );
      const server = online.find((entry) => entry.id === created.id);
      const agents = await call<AgentSummary[]>(context.page, "agent.listAgents", created.id);
      if (!server?.apiUrl) throw new Error("The local server has no API address.");
      const base = server.apiUrl;
      const challenge = randomBytes(32).toString("base64url");
      const ask = (path: string, headers: Record<string, string>) =>
        httpAnswer(new URL(path, base).toString(), headers).catch(failedAnswer);
      const compatibility = await ask("/v1/compatibility", TEAM_PROTOCOL);
      const compatibilityV1 = await ask("/v1/compatibility", {});
      const identity = await ask(`/v1/identity?challenge=${challenge}`, TEAM_PROTOCOL);
      const me = await ask("/v1/me", TEAM_PROTOCOL);
      const rustHostWarnings = serverLogLines(context, created.id, "Rust Team host");
      if (flagOn(context, "CODEBOT_RUST_TEAM") && rustHostWarnings && rustHostWarnings.length > 0)
        throw new Error(`The local server fell back to TypeScript: ${rustHostWarnings.join(" | ")}`);
      return {
        outcome: {
          online: true,
          scopedListAgents: Array.isArray(agents),
          compatibility: `${compatibility.status} ${compatibility.keys}`,
          compatibilityV1: `${compatibilityV1.status} ${compatibilityV1.keys}`,
          identity: `${identity.status} ${identity.keys}`,
          meUnauthenticated: me.status,
        },
        evidence: {
          apiUrl: base,
          agents: agents.length,
          serverLogFound: rustHostWarnings !== null,
          rustHostWarnings: rustHostWarnings ?? [],
          answers: toJson({ compatibility, compatibilityV1, identity, me }),
        },
      };
    } finally {
      await call(context.page, "localServers.delete", created.id).catch(() => undefined);
    }
  },
};

const restart: Scenario = {
  id: "restart",
  phase: "restart",
  title: "Graceful quit, relaunch on the same profile: data is kept and a new turn works",
  async run(context) {
    const id = agentId(context);
    const agents = await call<AgentSummary[]>(context.page, "agent.listAgents");
    const snapshot: Conversation = await conversation(context.page, id);
    const memories = await call<MemoryText[]>(context.page, "agent.listMemories", id).catch(() => NO_MEMORIES);
    const { reply } = await sendAndWait(context.page, id, "Hello again after the restart.", "E2E reply:", 90_000);
    return {
      outcome: {
        agentKept: agents.some((entry) => entry.id === id),
        conversationKept: replies(snapshot).some((message) => message.text.includes("E2E reply:")),
        memoryKept: memories.some((memory) => memory.text.includes(MEMORY_MARKER)),
        newTurn: reply.status,
      },
      evidence: {
        messages: snapshot.messages.length,
        list: messageList(snapshot),
        quit: context.state.get("quitFirst") ?? null,
      },
    };
  },
};

const crash: Scenario = {
  id: "crash",
  phase: "crash",
  title: "Kill the app mid-turn, relaunch: the turn is not stuck and a new turn works",
  async run(context) {
    const id = agentId(context);
    if (context.state.get("crashTurnStarted") !== "yes")
      throw new Skipped("No turn was running when the app was killed.");
    const settled = await until(
      "the killed turn is no longer active",
      () => conversation(context.page, id),
      (value) => value.activeTurnId === null && !replies(value).some((message) => message.status === "streaming"),
      60_000,
      500,
    );
    const killed = replies(settled).find(
      (message) => message.text.includes("E2E reply:") && message.turnId === context.state.get("crashTurnId"),
    );
    const { reply } = await sendAndWait(context.page, id, "Hello after the crash.", "E2E reply:", 90_000);
    return {
      outcome: {
        turnSettled: true,
        newTurn: reply.status,
      },
      evidence: {
        killedTurnStatus: killed?.status ?? null,
        orphans: context.state.get("crashOrphans") ?? "",
      },
    };
  },
};

export const SCENARIOS: Scenario[] = [
  boot,
  agent,
  explorer,
  ...PORT_SCENARIOS,
  skills,
  turn,
  tools,
  routines,
  workflows,
  browser,
  messaging,
  team,
  ...PROVIDER_SCENARIOS,
  restart,
  ...PROVIDER_RESTART_SCENARIOS,
  crash,
  // QA-E2E-B scenarios, only with CODEBOT_E2E_QA_B=1 (QA-E2E's runs stay as they were).
  ...(process.env.CODEBOT_E2E_QA_B === "1" ? QA_B_SCENARIOS : []),
  // BOOT scenarios, only with CODEBOT_E2E_BOOT=1 (run alone: they change the setup of the profile).
  ...(process.env.CODEBOT_E2E_BOOT === "1" ? BOOT_SCENARIOS : []),
  ...(process.env.CODEBOT_E2E_APPWALK === "1" ? APP_WALK_SCENARIOS : []),
  ...(process.env.CODEBOT_E2E_EVENT_MEMORY === "1" ? EVENT_MEMORY_SCENARIOS : []),
];
