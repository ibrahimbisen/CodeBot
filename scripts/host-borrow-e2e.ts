import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  type AccountUsageWindow,
  type AgentSummary,
  DEFAULT_MACHINE_ALERT_SETTINGS,
  DEFAULT_PROVIDER_ACCOUNT_ID,
  decodeHostBorrowOverview,
  decodeHostBorrowStatus,
  decodeHostBorrowStopResult,
  decodeMachineLoadReading,
  decodeMachineMetrics,
  type HostBorrowSettings,
  MAX_PROVIDER_ACCOUNTS,
  type MachineMetrics,
  PERSON_POOL_RULE_DEFAULT,
} from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { TEAM_API_ROUTES } from "@codebot/contracts/team-api-routes";
import { TEAM_APP_VERSION_HEADER, TEAM_PROTOCOL_VERSION_HEADER } from "@codebot/contracts/team-protocol";
import { teamCapabilitiesForProtocol, teamCapabilityHeaders } from "@codebot/contracts/team-protocol/current";
import { HOST_BORROW_CAPABILITY, HOST_BORROW_ROUTES } from "@codebot/contracts/team-protocol/host-borrow-v1";
import {
  MACHINE_LOAD_CAPABILITY,
  MACHINE_LOAD_FIELDS,
  MACHINE_LOAD_ROUTES,
} from "@codebot/contracts/team-protocol/machine-load-v1";
import {
  MACHINE_RESOURCES_CAPABILITY,
  MACHINE_RESOURCES_ROUTES,
} from "@codebot/contracts/team-protocol/machine-resources-v1";
import { PROVIDER_ACCOUNTS_ROUTES } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import { teamSideRouteCodec } from "@codebot/contracts/team-protocol/side-routes";
import { TEAM_PROTOCOL_V10 } from "@codebot/contracts/team-protocol/v10";
import { sourceText } from "@codebot/i18n/source";
import { MACHINE_PREFERENCE_WEIGHTS, machineLoad, machineScore } from "@codebot/ui/features/servers/machine-pick";
import { plugin } from "bun";
import { Effect } from "effect";
import {
  accountAllowed,
  accountBlock,
  personAccounts,
  personPoolOn,
  ruleCandidates,
} from "../src/backend/agent/person-accounts";
import { type PoolCandidate, pickPoolAccount } from "../src/backend/agent/provider-account-pool";
import { ProviderAccountStore } from "../src/backend/agent/provider-account-store";
import { ProviderAccounts, type ProviderAccountsHost } from "../src/backend/agent/provider-accounts";
import { providerLabel } from "../src/backend/agent/thread-items";
import type { AgentBrowserHost } from "../src/backend/agent/turn-lifecycle";
import { AgentService } from "../src/backend/agent-service";
import { AgentStore } from "../src/backend/agent-store";
import { CodeBotDatabase } from "../src/backend/codebot-database";
import { runCauseEffect } from "../src/backend/effect-boundary";
import { MailboxStore } from "../src/backend/mailbox-store";
import { SidebarLayoutStore } from "../src/backend/sidebar-layout-store";
import type { AgentAccessState } from "../src/main/agent-access-store";
import type {
  TeamApiBrowser,
  TeamApiMachine,
  TeamApiProviderAccounts,
  TeamApiSignInRelay,
} from "../src/main/team-api/dependencies";

const OUT = resolve(import.meta.dirname, "../.codebot-build/host-borrow-e2e");
const HOST_VERSION = "0.0.0-e2e";
const OWNER = { username: "owner-user", password: "owner-password-123" };
const MEMBER = { username: "mia", password: "member-password-123" };
const OTHER = { username: "noor", password: "member-password-456" };
const STEP_DEADLINE_MS = 60_000;
const PROVIDER = "codex" as const;
const SECRET = "e2e-secret-token-value";
const OWNER_AGENT = "agent-owner";
const MEMBER_AGENT = "agent-member";
const OTHER_AGENT = "agent-other";
const GB = 1024 ** 3;
const HOST_METRICS: MachineMetrics = {
  diskUsedBytes: 410 * GB,
  diskFreeBytes: 90 * GB,
  diskTotalBytes: 500 * GB,
  memoryAvailableBytes: 12 * GB,
  memoryTotalBytes: 32 * GB,
  cpuPercent: 14,
  cpuMillicores: 12_000,
  gpuPercent: 9,
  checkedAt: "2026-12-07T12:00:00.000Z",
};
const MEMBER_LOAD = {
  cpuPercent: 14,
  cpuMillicores: 12_000,
  memoryAvailableBytes: 12 * GB,
  memoryTotalBytes: 32 * GB,
  gpuPercent: 9,
};

plugin({
  name: "host-borrow-electron-boundary",
  setup(build) {
    class Inert {}
    build.module("electron", () => ({
      loader: "object",
      exports: {
        app: { getPath: () => tmpdir(), getVersion: () => HOST_VERSION, isPackaged: false, on: () => undefined },
        BrowserWindow: Object.assign(class extends Inert {}, { getAllWindows: () => [] }),
        MessageChannelMain: class extends Inert {},
        Notification: Object.assign(class extends Inert {}, { isSupported: () => false }),
        clipboard: {},
        dialog: {},
        ipcMain: { handle: () => undefined, removeHandler: () => undefined, on: () => undefined },
        nativeImage: {},
        net: {},
        powerMonitor: { on: () => undefined },
        safeStorage: { isEncryptionAvailable: () => false },
        screen: {},
        session: {},
        shell: { openExternal: async () => undefined },
        systemPreferences: {},
        webContents: { getAllWebContents: () => [] },
      },
    }));
  },
});

const { TeamApiServer } = await import("../src/main/team-api-server");
const { TeamStore } = await import("../src/main/team-store");
const { HostBorrowService } = await import("../src/main/host-borrow-service");
const { personHoldsOwnAccounts } = await import("../src/main/leftover-limits/leftover-host");

interface Step {
  name: string;
  passed: boolean;
  detail?: unknown;
  error?: string;
}

const report: { passed: boolean; unverified: string[]; steps: Step[] } = {
  passed: false,
  unverified: [
    "Real provider sign-in. A stand-in relay saves the new account in the real account store, without a provider CLI.",
    "Real turns. The check drives the same account filter, pool pick and start rule that the agent service and the drain scheduler use, without a provider process.",
    "Real idle time. The check sets the idle seconds that Electron's powerMonitor gives the host.",
  ],
  steps: [],
};

async function step<T>(name: string, run: () => Promise<T> | T): Promise<T> {
  process.stdout.write(`- ${name}\n`);
  let deadline: ReturnType<typeof setTimeout> | undefined;
  try {
    const value = await Promise.race([
      Promise.resolve().then(run),
      new Promise<never>((_, reject) => {
        deadline = setTimeout(() => reject(new Error(`No result within ${STEP_DEADLINE_MS} ms.`)), STEP_DEADLINE_MS);
      }),
    ]);
    report.steps.push({ name, passed: true, detail: value });
    return value;
  } catch (error) {
    report.steps.push({ name, passed: false, error: error instanceof Error ? error.message : String(error) });
    throw error;
  } finally {
    clearTimeout(deadline);
  }
}

const unused = () => Effect.die(new Error("Not used by this check."));
const notUsed = (): never => {
  throw new Error("Not used by this check.");
};
const agentBrowser: AgentBrowserHost = {
  listTabs: () => [],
  toolCanUseTab: () => false,
  beginTakeover: unused,
  endTakeover: () => {},
  userControlTabFor: () => null,
  awaitUserControlRelease: unused,
  resolveUploadTarget: unused,
  handleDynamicTool: unused,
  onChanged: () => () => {},
  onControlChanged: () => () => {},
  onDocumentChanged: () => () => {},
  clearControls: () => {},
  endControl: () => {},
  close: () => Effect.void,
  clearAgentSession: () => Effect.void,
  shareTab: () => undefined,
  unshareThread: () => undefined,
  agentTab: () => null,
};
const teamBrowser: TeamApiBrowser = {
  listTabs: () => [],
  getControlState: () => ({ sessions: [] }),
  open: unused,
  activate: unused,
  navigate: unused,
  reload: unused,
  stop: unused,
  answerPermission: unused,
  takeUserControl: unused,
  startTeach: unused,
  stopTeach: () => [],
  releaseUserControl: () => {},
  releaseUserControlHeldBy: () => {},
  releaseUserControlRefused: () => {},
  close: unused,
  capturePreview: unused,
  setVisible: unused,
  getDisplayState: () => ({ tabs: [], activeTabId: null }),
  loadUrl: unused,
  isPrivate: () => false,
  startView: unused,
  dispatchViewInput: unused,
  copyViewSelection: unused,
  answerViewDialog: unused,
  importSignIn: unused,
  answerHttpSignIn: unused,
};

function accountsHost(): ProviderAccountsHost {
  const fail = (name: string) => () => {
    throw new Error(`${name} is not used by this check.`);
  };
  return {
    apiKey: () => null,
    defaultUsesApiKey: () => false,
    accountKey: () => null,
    saveAccountKey: fail("saveAccountKey"),
    scope: fail("scope"),
    cli: () => undefined,
    defaultLogin: () => null,
    signInTemp: () => undefined,
    authenticate: fail("authenticate"),
    stopClient: fail("stopClient"),
    agentClient: () => null,
    isAccountBusy: () => false,
    stopAgentClients: fail("stopAgentClients"),
    readUsage: fail("readUsage"),
    readModels: fail("readModels"),
    resetCredits: () => undefined,
    consumeUsageReset: fail("consumeUsageReset"),
    changed: () => {},
    usageChanged: () => {},
    redact: (text) => text,
  };
}

function agentSummary(id: string, providerAccountId?: string): AgentSummary {
  return {
    id,
    name: id,
    title: "",
    description: "",
    notifications: true,
    provider: PROVIDER,
    model: "gpt-5.5",
    reasoningEffort: "medium",
    threadId: null,
    workspacePath: "",
    preview: "",
    updatedAt: null,
    avatarSeed: id,
    avatarHue: null,
    avatarUrl: null,
    ...(providerAccountId ? { providerAccountId } : {}),
  };
}

const root = await mkdtemp(join(tmpdir(), "codebot-host-borrow-"));
const userData = join(root, "user-data");
const home = join(root, "home");
const borrowFile = join(userData, "codebot-host-borrow-v1.json");

let idleSeconds: number | null = 0;
let clock: Date | null = null;
const owners: Record<string, string> = {};
const working = new Set<string>();
const stopRequests: string[][] = [];
const moves: { agentId: string; providerAccountId: string | undefined }[] = [];
let peopleChanged = 0;
let machineReads = 0;
const hostMachine: TeamApiMachine = {
  metrics: () =>
    Effect.sync(() => {
      machineReads += 1;
      return HOST_METRICS;
    }),
  alerts: () => DEFAULT_MACHINE_ALERT_SETTINGS,
  setAlerts: () => Effect.die(new Error("Not used by this check.")),
  canBeResponsible: () => false,
  pending: () => [],
  subscribe: () => () => {},
};
const listedAgents = [agentSummary(OWNER_AGENT), agentSummary(MEMBER_AGENT), agentSummary(OTHER_AGENT)];

interface Host {
  database: CodeBotDatabase;
  agents: AgentService;
  team: InstanceType<typeof TeamStore>;
  accountStore: ProviderAccountStore;
  accounts: ProviderAccounts;
  borrow: InstanceType<typeof HostBorrowService>;
  server: InstanceType<typeof TeamApiServer>;
  port: number;
}

let host: Host | null = null;

function current(): Host {
  assert.ok(host, "The host is not running.");
  return host;
}

function personRows(accounts: ProviderAccounts) {
  return accounts.personRows().map((row) => ({ ...row, state: "connected" as const }));
}

function providerAccounts(accounts: ProviderAccounts): TeamApiProviderAccounts {
  return {
    list: () => ({
      providers: [{ provider: PROVIDER, accounts: accounts.rows(PROVIDER, null, null) ?? [] }],
      agents: [],
    }),
    models: notUsed,
    pools: () => ({ pools: [] }),
    setPool: unused,
    liveVoiceAccount: () => ({ accountId: null }),
    setLiveVoiceAccount: unused,
    usage: unused,
    usageDetails: unused,
    startSignIn: unused,
    signInStatus: notUsed,
    cancelSignIn: unused,
    connectKey: unused,
    startCodeSignIn: unused,
    submitCodeSignIn: notUsed,
    codeSignInStatus: notUsed,
    cancelCodeSignIn: unused,
    rename: unused,
    remove: unused,
    setAgentAccount: unused,
  };
}

function signInRelay(store: ProviderAccountStore): TeamApiSignInRelay {
  return {
    startMcp: unused,
    startProvider: unused,
    startProviderAccount: (_memberId, provider) =>
      store.create(provider).pipe(
        Effect.orDie,
        Effect.flatMap((account) =>
          account
            ? Effect.succeed({ flowId: `flow-${account.id}`, expiresAt: Date.now() + 60_000 })
            : Effect.die(
                new Error(
                  sourceText("error.provider.accountLimit", {
                    provider: providerLabel(provider),
                    limit: MAX_PROVIDER_ACCOUNTS,
                  }),
                ),
              ),
        ),
      ),
    startLink: notUsed,
    status: notUsed,
    complete: unused,
    cancel: unused,
  };
}

async function startHost(): Promise<Host> {
  const database = new CodeBotDatabase(userData);
  const agentStore = new AgentStore(userData, home, database);
  const mailbox = new MailboxStore(userData, agentStore.sharedRoot, agentStore.database);
  const sidebar = new SidebarLayoutStore(join(userData, "sidebar-layout.json"));
  const team = new TeamStore(join(userData, "codebot-team-server-v2.json"));
  const accountStore = new ProviderAccountStore(
    join(userData, "provider-accounts.json"),
    join(userData, "provider-accounts"),
  );
  await runCauseEffect(sidebar.initialize());
  await runCauseEffect(agentStore.initialize());
  await runCauseEffect(mailbox.initialize());
  await runCauseEffect(team.initialize());
  await runCauseEffect(accountStore.load());
  if (!team.getIdentity()) await runCauseEffect(team.configure("E2E Host", OWNER.username, OWNER.password));
  const agents = new AgentService({ store: agentStore, mailbox, browser: agentBrowser, sidebarLayout: sidebar });
  const accounts = new ProviderAccounts(accountStore, accountsHost());
  const borrow = new HostBorrowService({
    path: borrowFile,
    service: {
      listAgents: () => listedAgents,
      personAccountRows: () => personRows(accounts),
      updateAgent: (input) =>
        Effect.sync(() => {
          moves.push({ agentId: input.agentId, providerAccountId: input.providerAccountId ?? undefined });
          return agentSummary(input.agentId, input.providerAccountId ?? undefined);
        }),
      removeProviderAccount: (provider, accountId) =>
        Effect.gen(function* () {
          const account = accountStore.get(provider, accountId);
          if (account) yield* accountStore.remove(account).pipe(Effect.orDie);
          return agents.getStatus();
        }),
      workingAgentIds: () => [...working],
      stopTurns: (agentIds) =>
        Effect.sync(() => {
          stopRequests.push([...agentIds].sort());
          return [...agentIds].filter((agentId) => working.has(agentId)).length;
        }),
      peopleChanged: () => {
        peopleChanged += 1;
      },
    },
    team,
    agentAccess: {
      levels: (): AgentAccessState => ({ revision: 1, everyone: {}, roles: [], owners }),
    },
    idleSeconds: () => idleSeconds,
    now: () => clock ?? new Date(),
  });
  await runCauseEffect(borrow.load());
  const server = new TeamApiServer({
    store: team,
    agents,
    mailbox,
    browser: teamBrowser,
    sidebarLayout: sidebar,
    appVersion: HOST_VERSION,
    providerAccounts: providerAccounts(accounts),
    signInRelay: signInRelay(accountStore),
    hostBorrow: borrow,
    machine: hostMachine,
  });
  const port = await Effect.runPromise(server.start());
  return { database, agents, team, accountStore, accounts, borrow, server, port };
}

async function stopHost(): Promise<void> {
  if (!host) return;
  const stopping = host;
  host = null;
  stopping.borrow.close();
  await Effect.runPromise(stopping.server.stop()).catch(() => undefined);
  await runCauseEffect(stopping.agents.stop()).catch(() => undefined);
  stopping.database.close();
}

const CURRENT = teamCapabilitiesForProtocol(TEAM_PROTOCOL_V10);

interface Reply {
  status: number;
  body: unknown;
}

async function call(
  path: string,
  input: { token?: string; body?: unknown; capabilities?: readonly string[] } = {},
): Promise<Reply> {
  const headers: Record<string, string> = {
    Accept: "application/json",
    "Content-Type": "application/json",
    [TEAM_PROTOCOL_VERSION_HEADER]: String(TEAM_PROTOCOL_V10),
    [TEAM_APP_VERSION_HEADER]: HOST_VERSION,
    ...teamCapabilityHeaders(TEAM_PROTOCOL_V10, input.capabilities ?? CURRENT),
  };
  if (input.token) headers.Authorization = `Bearer ${input.token}`;
  const response = await fetch(`http://127.0.0.1:${current().port}${path}`, {
    method: "POST",
    headers,
    body: JSON.stringify(input.body ?? {}),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

function ok<A>(reply: Reply, label: string, decode: (value: unknown) => A): A {
  assert.equal(reply.status, 200, `${label}: ${reply.status} ${JSON.stringify(reply.body)}`);
  return decode(reply.body);
}

function sessionToken(body: unknown, label: string): string {
  assert.ok(isDynamicRecord(body) && typeof body.sessionToken === "string", `${label}: no session.`);
  return body.sessionToken;
}

async function login(user: { username: string; password: string }): Promise<string> {
  return ok(await call(TEAM_API_ROUTES.auth.login, { body: user }), "sign-in", (body) => sessionToken(body, "sign-in"));
}

async function joinAs(inviteToken: string, user: { username: string; password: string }) {
  const reply = await call(TEAM_API_ROUTES.join.server, { body: { inviteToken, ...user } });
  assert.equal(reply.status, 201, `join: ${reply.status} ${JSON.stringify(reply.body)}`);
  const token = sessionToken(reply.body, "join");
  const member = isDynamicRecord(reply.body) && isDynamicRecord(reply.body.member) ? reply.body.member : null;
  assert.ok(member && typeof member.id === "string" && member.role === "member", "join: not a member.");
  return { token, id: member.id };
}

async function status(token: string) {
  return ok(await call(HOST_BORROW_ROUTES.status, { token }), "status", decodeHostBorrowStatus);
}

async function overview(token: string) {
  return ok(await call(HOST_BORROW_ROUTES.overview, { token }), "overview", decodeHostBorrowOverview);
}

async function settings(token: string, change: Partial<HostBorrowSettings>) {
  const before = (await overview(token)).settings;
  return ok(
    await call(HOST_BORROW_ROUTES.update, { token, body: { ...before, ...change } }),
    "update",
    decodeHostBorrowOverview,
  );
}

function window(usedPercent: number, resetsInHours: number, nowSeconds: number): AccountUsageWindow {
  return { usedPercent, windowDurationMins: 7 * 24 * 60, resetsAt: Math.round(nowSeconds + resetsInHours * 3600) };
}

function candidate(accountId: string, usedPercent: number, resetsInHours: number, now: number): PoolCandidate {
  return { accountId, reading: { primary: window(usedPercent, resetsInHours, now), secondary: null } };
}

function ownedBy(accountId: string): string | null {
  return personAccounts().ownerOf(accountId);
}

try {
  host = await startHost();
  const ownerToken = await login(OWNER);
  const ownerId = current()
    .team.listMembers()
    .find((member) => member.role === "owner")?.id;
  assert.ok(ownerId, "The host has no owner.");

  await step("the accounts that the owner had before stay the owner's accounts", async () => {
    const store = current().accountStore;
    while (store.list(PROVIDER).length < MAX_PROVIDER_ACCOUNTS - 1) {
      const added = await runCauseEffect(store.create(PROVIDER));
      assert.ok(added, "The owner could not add an account.");
    }
    const extra = await runCauseEffect(store.create(PROVIDER));
    assert.equal(extra, null, "The owner got a 21st account.");
    const ids = store.list(PROVIDER).map((account) => account.id);
    assert.ok(
      ids.every((id) => ownedBy(id) === null),
      "An owner account got a person.",
    );
    const rows = current().accounts.rows(PROVIDER, null, null) ?? [];
    assert.equal(rows.length, MAX_PROVIDER_ACCOUNTS);
    return { ownerAccounts: rows.length };
  });

  const invite = await runCauseEffect(current().team.createInvite("member"));
  const member = await joinAs(invite.token, MEMBER);
  const otherInvite = await runCauseEffect(current().team.createInvite("member"));
  const other = await joinAs(otherInvite.token, OTHER);
  owners[MEMBER_AGENT] = member.id;
  owners[OTHER_AGENT] = other.id;
  owners[OWNER_AGENT] = ownerId;

  await step("by default members wait while the owner is active, and both see it", async () => {
    assert.ok(CURRENT.includes(HOST_BORROW_CAPABILITY), "The current client list has no host-borrow-v1.");
    idleSeconds = 0;
    const read = await status(member.token);
    assert.equal(read.mode, "idle");
    assert.equal(read.idleMinutes, 10);
    assert.equal(read.borrowable, false);
    assert.equal(read.reason, "owner-active");
    assert.equal(personAccounts().mayStart(MEMBER_AGENT), false, "Member work did not wait by default.");
    assert.equal(personAccounts().mayStart(OWNER_AGENT), true);
    assert.equal(read.fallback, false, "A member got fallback by default.");
    assert.deepEqual(read.accounts, []);
    const seen = await overview(ownerToken);
    assert.equal(seen.ruleChosen, false, "The owner is not told about the default rule.");
    assert.equal(seen.settings.mode, "idle");
    const kept = await settings(ownerToken, {});
    assert.equal(kept.ruleChosen, true, "Keeping the rule did not save the choice.");
    assert.equal(kept.settings.mode, "idle");
    idleSeconds = 11 * 60;
    assert.equal((await status(member.token)).borrowable, true, "Member work did not start when the owner was away.");
    idleSeconds = 0;
    return {
      mode: read.mode,
      reason: read.reason,
      ruleChosenBefore: seen.ruleChosen,
      ruleChosenAfter: kept.ruleChosen,
    };
  });

  await step("a member gets 403 on the owner routes, and the owner gets 403 on the member sign-in", async () => {
    const replies = {
      overview: await call(HOST_BORROW_ROUTES.overview, { token: member.token }),
      update: await call(HOST_BORROW_ROUTES.update, {
        token: member.token,
        body: { mode: "always", idleMinutes: 10, hours: null, fallback: [member.id] },
      }),
      stopAll: await call(HOST_BORROW_ROUTES.stopAll, { token: member.token }),
      ownerSignIn: await call(HOST_BORROW_ROUTES.signIn, { token: ownerToken, body: { provider: PROVIDER } }),
    };
    for (const [label, reply] of Object.entries(replies)) assert.equal(reply.status, 403, label);
    assert.equal((await overview(ownerToken)).settings.fallback.length, 0, "A member changed the settings.");
    return Object.fromEntries(Object.entries(replies).map(([label, reply]) => [label, reply.status]));
  });

  await step(
    "a member reads only the CPU, memory and GPU load, and only while the owner shares the computer",
    async () => {
      assert.ok(CURRENT.includes(MACHINE_LOAD_CAPABILITY), "The current client list has no machine-load-v1.");
      idleSeconds = 0;
      const readsBefore = machineReads;
      const closed = await call(MACHINE_LOAD_ROUTES.load, { token: member.token });
      assert.equal(closed.status, 403, `closed: ${closed.status} ${JSON.stringify(closed.body)}`);
      assert.ok(
        isDynamicRecord(closed.body) && closed.body.error === sourceText("error.host.borrowLoadNotShared"),
        "The refusal does not say that the owner does not share the computer.",
      );
      assert.equal(machineReads, readsBefore, "The host read the machine for a member that it refused.");
      const memberFull = await call(MACHINE_RESOURCES_ROUTES.metrics, { token: member.token });
      assert.equal(memberFull.status, 403, "A member read the full machine details.");

      const ownerFull = ok(
        await call(MACHINE_RESOURCES_ROUTES.metrics, { token: ownerToken }),
        "owner metrics",
        decodeMachineMetrics,
      );
      assert.deepEqual(ownerFull, HOST_METRICS, "The owner no longer gets the full machine details.");
      const ownerLoad = await call(MACHINE_LOAD_ROUTES.load, { token: ownerToken });
      assert.equal(ownerLoad.status, 200, `owner load: ${ownerLoad.status} ${JSON.stringify(ownerLoad.body)}`);
      assert.deepEqual(ownerLoad.body, MEMBER_LOAD);

      idleSeconds = 11 * 60;
      assert.equal((await status(member.token)).borrowable, true, "The computer is not shared after the owner left.");
      const shared = await call(MACHINE_LOAD_ROUTES.load, { token: member.token });
      assert.equal(shared.status, 200, `shared: ${shared.status} ${JSON.stringify(shared.body)}`);
      assert.ok(isDynamicRecord(shared.body), "The load is not an object.");
      assert.deepEqual(Object.keys(shared.body).sort(), [...MACHINE_LOAD_FIELDS].sort(), "The load has extra fields.");
      assert.deepEqual(shared.body, MEMBER_LOAD);
      const text = JSON.stringify(shared.body);
      for (const hidden of ["disk", "checkedAt", "2026-12-07", String(500 * GB), String(90 * GB)])
        assert.equal(text.includes(hidden), false, `The member load shows ${hidden}.`);
      const reading = decodeMachineLoadReading(shared.body);
      const now = Date.now();
      const score = machineScore(machineLoad(reading, now), MACHINE_PREFERENCE_WEIGHTS.normal, now);
      assert.ok(score !== null && score > 0, "Auto cannot use the load that a member reads.");

      const oldClient = await call(MACHINE_LOAD_ROUTES.load, {
        token: member.token,
        capabilities: CURRENT.filter((capability) => capability !== MACHINE_LOAD_CAPABILITY),
      });
      assert.equal(oldClient.status, 400, "A client without machine-load-v1 read the load.");
      assert.ok(CURRENT.includes(MACHINE_RESOURCES_CAPABILITY));

      idleSeconds = 0;
      const closedAgain = await call(MACHINE_LOAD_ROUTES.load, { token: member.token });
      assert.equal(closedAgain.status, 403, "A member still reads the load after the owner came back.");
      return {
        closed: closed.status,
        memberFull: memberFull.status,
        owner: ownerLoad.status,
        shared: shared.body,
        score,
        oldClient: oldClient.status,
        closedAgain: closedAgain.status,
      };
    },
  );

  const memberAccounts = await step(
    "a member adds 20 own accounts while the owner holds 20, and the 21st is refused",
    async () => {
      for (let index = 1; index <= MAX_PROVIDER_ACCOUNTS; index += 1) {
        const reply = await call(HOST_BORROW_ROUTES.signIn, { token: member.token, body: { provider: PROVIDER } });
        assert.equal(reply.status, 200, `Add ${index}: ${reply.status} ${JSON.stringify(reply.body)}`);
      }
      const refused = await call(HOST_BORROW_ROUTES.signIn, { token: member.token, body: { provider: PROVIDER } });
      assert.equal(refused.status, 409, `The 21st account: ${refused.status}`);
      const own = current()
        .accountStore.list(PROVIDER)
        .filter((account) => ownedBy(account.id) === member.id)
        .map((account) => account.id);
      assert.equal(own.length, MAX_PROVIDER_ACCOUNTS);
      const read = await status(member.token);
      assert.equal(read.accounts.length, MAX_PROVIDER_ACCOUNTS);
      assert.equal(personAccounts().pendingOwner(PROVIDER), null, "A refused sign-in kept its claim.");
      return own;
    },
  );

  const otherAccount = await step("a second member with no account is told so, then adds one own account", async () => {
    assert.equal(
      accountBlock(OTHER_AGENT, PROVIDER, DEFAULT_PROVIDER_ACCOUNT_ID),
      sourceText("error.host.borrowNoOwnAccount", { provider: providerLabel(PROVIDER) }),
    );
    ok(
      await call(HOST_BORROW_ROUTES.signIn, { token: other.token, body: { provider: PROVIDER } }),
      "other sign-in",
      isDynamicRecord,
    );
    const own = current()
      .accountStore.list(PROVIDER)
      .find((account) => ownedBy(account.id) === other.id);
    assert.ok(own, "The second member has no account.");
    return own.id;
  });

  await step("the owner's account list shows no member account and stays within the wire limit", async () => {
    const reply = await call(PROVIDER_ACCOUNTS_ROUTES.list, { token: ownerToken, body: { provider: PROVIDER } });
    const codec = teamSideRouteCodec(PROVIDER_ACCOUNTS_ROUTES.list);
    assert.ok(codec, "The account list has no codec.");
    const body = codec.response(PROVIDER_ACCOUNTS_ROUTES.list, reply.status, reply.body, {
      providerManyAccounts: true,
    });
    assert.ok(isDynamicRecord(body) && Array.isArray(body.providers) && isDynamicRecord(body.providers[0]));
    const rows = body.providers[0].accounts;
    assert.ok(Array.isArray(rows));
    const ids = rows.map((row) => (isDynamicRecord(row) ? row.id : null));
    assert.equal(ids.length, MAX_PROVIDER_ACCOUNTS);
    assert.ok(ids.every((id) => typeof id === "string" && !memberAccounts.includes(id) && id !== otherAccount));
    return { ownerRows: ids.length, storedAccounts: current().accountStore.list(PROVIDER).length };
  });

  await step("the owner sees that member accounts exist, never their secrets", async () => {
    const memberHome = current().accountStore.get(PROVIDER, memberAccounts[0] ?? "");
    assert.ok(memberHome, "No member account home.");
    writeFileSync(join(current().accountStore.home(memberHome), "auth.json"), JSON.stringify({ token: SECRET }));
    const reply = await call(HOST_BORROW_ROUTES.overview, { token: ownerToken });
    const read = ok(reply, "overview", decodeHostBorrowOverview);
    const row = read.members.find((entry) => entry.memberId === member.id);
    assert.equal(row?.accounts.length, MAX_PROVIDER_ACCOUNTS);
    const text = JSON.stringify(reply.body);
    assert.equal(text.includes(SECRET), false, "The overview holds a secret.");
    assert.equal(text.includes(current().accountStore.home(memberHome)), false, "The overview holds a path.");
    return { members: read.members.map((entry) => ({ name: entry.name, accounts: entry.accounts.length })) };
  });

  await step("no cross-person use: each agent may use only its person's accounts", () => {
    const ownerAccount = current().accountStore.list(PROVIDER)[0]?.id;
    assert.ok(ownerAccount && ownedBy(ownerAccount) === null);
    const memberAccount = memberAccounts[0];
    assert.ok(memberAccount);
    const table = {
      ownerOnOwn: accountAllowed(OWNER_AGENT, ownerAccount),
      ownerOnDefault: accountAllowed(OWNER_AGENT, DEFAULT_PROVIDER_ACCOUNT_ID),
      ownerOnMember: accountAllowed(OWNER_AGENT, memberAccount),
      ownerOnOther: accountAllowed(OWNER_AGENT, otherAccount),
      memberOnOwn: accountAllowed(MEMBER_AGENT, memberAccount),
      memberOnOwner: accountAllowed(MEMBER_AGENT, ownerAccount),
      memberOnDefault: accountAllowed(MEMBER_AGENT, DEFAULT_PROVIDER_ACCOUNT_ID),
      memberOnOther: accountAllowed(MEMBER_AGENT, otherAccount),
      otherOnMember: accountAllowed(OTHER_AGENT, memberAccount),
      unknownAgentOnMember: accountAllowed("agent-unknown", memberAccount),
      noAgentOnMember: accountAllowed(undefined, memberAccount),
    };
    assert.deepEqual(table, {
      ownerOnOwn: true,
      ownerOnDefault: true,
      ownerOnMember: false,
      ownerOnOther: false,
      memberOnOwn: true,
      memberOnOwner: false,
      memberOnDefault: false,
      memberOnOther: false,
      otherOnMember: false,
      unknownAgentOnMember: false,
      noAgentOnMember: false,
    });
    const name = providerLabel(PROVIDER);
    assert.equal(
      accountBlock(OWNER_AGENT, PROVIDER, memberAccount),
      sourceText("error.host.borrowOtherPersonAccount", { provider: name }),
    );
    assert.equal(
      accountBlock(MEMBER_AGENT, PROVIDER, ownerAccount),
      sourceText("error.host.borrowUseOwnAccount", { provider: name }),
    );
    assert.equal(accountBlock(MEMBER_AGENT, PROVIDER, memberAccount), null);
    return table;
  });

  await step("with fallback on for one member, only that member may use the owner's accounts", async () => {
    await settings(ownerToken, { fallback: [other.id] });
    const ownerAccount = current().accountStore.list(PROVIDER)[0]?.id;
    const memberAccount = memberAccounts[0];
    const table = {
      otherOnOwner: accountAllowed(OTHER_AGENT, ownerAccount),
      otherOnDefault: accountAllowed(OTHER_AGENT, DEFAULT_PROVIDER_ACCOUNT_ID),
      otherOnMember: accountAllowed(OTHER_AGENT, memberAccount),
      memberOnOwner: accountAllowed(MEMBER_AGENT, ownerAccount),
      ownerOnOther: accountAllowed(OWNER_AGENT, otherAccount),
    };
    assert.deepEqual(table, {
      otherOnOwner: true,
      otherOnDefault: true,
      otherOnMember: false,
      memberOnOwner: false,
      ownerOnOther: false,
    });
    assert.equal((await status(other.token)).fallback, true);
    assert.equal((await status(member.token)).fallback, false);
    await settings(ownerToken, { fallback: [] });
    assert.equal(accountAllowed(OTHER_AGENT, ownerAccount), false, "Fallback stayed on.");
    return table;
  });

  await step("leftover limits give each person only their own accounts", () => {
    const ownerAccount = current().accountStore.list(PROVIDER)[0]?.id;
    const memberAccount = memberAccounts[0];
    assert.ok(ownerAccount && memberAccount);
    const known = [DEFAULT_PROVIDER_ACCOUNT_ID, ownerAccount, memberAccount, otherAccount].map((accountId) => ({
      provider: PROVIDER,
      accountId,
    }));
    const ids = (key: string, owner: boolean) =>
      personHoldsOwnAccounts({ key, name: key, owner }, known).map((account) => account.accountId);
    const held = { owner: ids("owner", true), member: ids(member.id, false), other: ids(other.id, false) };
    assert.deepEqual(held, {
      owner: [DEFAULT_PROVIDER_ACCOUNT_ID, ownerAccount],
      member: [memberAccount],
      other: [otherAccount],
    });
    return { owner: held.owner.length, member: held.member.length, other: held.other.length };
  });

  await step("pool rotation picks only from the agent's own person, even when others have more left", () => {
    const now = Date.now() / 1000;
    const all = current()
      .accountStore.list(PROVIDER)
      .map((account) => account.id);
    const picks: Record<string, string[]> = { owner: [], member: [], other: [] };
    for (let round = 0; round < 40; round += 1) {
      const candidates = [DEFAULT_PROVIDER_ACCOUNT_ID, ...all].map((accountId, index) => {
        const person = ownedBy(accountId);
        const used = person === null ? (round * 7 + index) % 95 : 40 + ((round * 13 + index) % 59);
        return candidate(accountId, round % 3 === 0 && person === null ? 1 : used, 5 + (index % 30), now);
      });
      for (const [label, agentId] of [
        ["owner", OWNER_AGENT],
        ["member", MEMBER_AGENT],
        ["other", OTHER_AGENT],
      ] as const) {
        const person = personAccounts().personOf(agentId);
        const allowed = candidates.filter((entry) => accountAllowed(agentId, entry.accountId));
        const mine = ruleCandidates(agentId, PROVIDER, allowed, now);
        const inUse = allowed[round % Math.max(1, allowed.length)]?.accountId ?? null;
        const pick = pickPoolAccount(mine, inUse, now);
        if (pick === null) continue;
        picks[label]?.push(pick);
        const pickOwner = pick === DEFAULT_PROVIDER_ACCOUNT_ID ? null : ownedBy(pick);
        assert.equal(pickOwner, person, `${label} picked an account of ${pickOwner ?? "the host"}.`);
      }
    }
    assert.ok((picks.member?.length ?? 0) > 0 && (picks.owner?.length ?? 0) > 0, "No picks were made.");
    return {
      ownerPicks: picks.owner?.length,
      memberPicks: picks.member?.length,
      otherPicks: picks.other?.length,
      crossPersonPicks: 0,
    };
  });

  await step("a member turns on the own pool with the default rule, and the rule filters the candidates", async () => {
    assert.equal(personPoolOn(MEMBER_AGENT, PROVIDER), false);
    assert.equal(personPoolOn(OWNER_AGENT, PROVIDER), null, "The owner's agents left the host pool.");
    const saved = ok(
      await call(HOST_BORROW_ROUTES.pool, {
        token: member.token,
        body: { provider: PROVIDER, enabled: true, rule: PERSON_POOL_RULE_DEFAULT },
      }),
      "pool",
      decodeHostBorrowStatus,
    );
    assert.deepEqual(saved.pools, [{ provider: PROVIDER, enabled: true, rule: PERSON_POOL_RULE_DEFAULT }]);
    assert.equal(personPoolOn(MEMBER_AGENT, PROVIDER), true);
    assert.equal(personPoolOn(OTHER_AGENT, PROVIDER), false, "One member's pool changed another member.");
    const now = Date.now() / 1000;
    const [fits, lowLeft, lateReset] = memberAccounts;
    assert.ok(fits && lowLeft && lateReset);
    const mixed = [candidate(fits, 20, 10, now), candidate(lowLeft, 70, 10, now), candidate(lateReset, 20, 100, now)];
    assert.deepEqual(
      ruleCandidates(MEMBER_AGENT, PROVIDER, mixed, now).map((entry) => entry.accountId),
      [fits],
    );
    assert.equal(ruleCandidates(OTHER_AGENT, PROVIDER, mixed, now).length, 3, "The rule reached another person.");
    const none = [candidate(lowLeft, 70, 10, now), candidate(lateReset, 20, 100, now)];
    assert.equal(ruleCandidates(MEMBER_AGENT, PROVIDER, none, now).length, 2, "No fit must keep all candidates.");
    return { rule: PERSON_POOL_RULE_DEFAULT };
  });

  await step("the idle rule: member work waits while the owner is active, and starts when idle", async () => {
    const before = peopleChanged;
    await settings(ownerToken, { mode: "idle", idleMinutes: 10 });
    idleSeconds = 60;
    const active = await status(member.token);
    const startActive = {
      member: personAccounts().mayStart(MEMBER_AGENT),
      owner: personAccounts().mayStart(OWNER_AGENT),
    };
    const pickerActive = {
      member: current().borrow.isBorrowableFor(member.id),
      owner: current().borrow.isBorrowableFor(ownerId),
    };
    idleSeconds = 11 * 60;
    current().borrow.tick();
    const idle = await status(member.token);
    const startIdle = personAccounts().mayStart(MEMBER_AGENT);
    idleSeconds = null;
    const headless = await status(member.token);
    idleSeconds = 0;
    current().borrow.tick();
    assert.equal(active.borrowable, false);
    assert.equal(active.reason, "owner-active");
    assert.deepEqual(startActive, { member: false, owner: true });
    assert.deepEqual(pickerActive, { member: false, owner: true });
    assert.equal(idle.borrowable, true);
    assert.equal(startIdle, true);
    assert.equal(headless.borrowable, true, "A host with no idle reading must count as idle.");
    assert.ok(peopleChanged > before, "The drain did not hear the change.");
    return { active: active.reason, idle: idle.reason, wakeUps: peopleChanged - before };
  });

  await step("allowed hours, also over midnight, and the never rule", async () => {
    await settings(ownerToken, { mode: "always", hours: { start: 9 * 60, end: 17 * 60 } });
    clock = new Date(2026, 11, 7, 20, 0);
    const evening = (await status(member.token)).reason;
    clock = new Date(2026, 11, 7, 10, 0);
    const day = (await status(member.token)).reason;
    await settings(ownerToken, { hours: { start: 22 * 60, end: 6 * 60 } });
    clock = new Date(2026, 11, 7, 23, 30);
    const night = (await status(member.token)).reason;
    clock = new Date(2026, 11, 8, 7, 0);
    const morning = (await status(member.token)).reason;
    clock = null;
    await settings(ownerToken, { mode: "never", hours: null });
    const never = await status(member.token);
    const ownerStatus = await status(ownerToken);
    assert.deepEqual(
      { evening, day, night, morning, never: never.reason },
      { evening: "outside-hours", day: "allowed", night: "allowed", morning: "outside-hours", never: "never" },
    );
    assert.equal(personAccounts().mayStart(MEMBER_AGENT), false);
    assert.equal(personAccounts().mayStart(OWNER_AGENT), true);
    assert.equal(ownerStatus.borrowable, true, "The never rule stopped the owner.");
    await settings(ownerToken, { mode: "always" });
    return { evening, day, night, morning, never: never.reason };
  });

  await step("Stop all stops only member turns and holds new member work", async () => {
    working.clear();
    working.add(OWNER_AGENT);
    working.add(MEMBER_AGENT);
    const seen = await overview(ownerToken);
    assert.deepEqual(
      seen.members.find((entry) => entry.memberId === member.id)?.runningAgentIds,
      [MEMBER_AGENT],
      "The overview does not show the running member agent.",
    );
    const result = ok(
      await call(HOST_BORROW_ROUTES.stopAll, { token: ownerToken }),
      "stop all",
      decodeHostBorrowStopResult,
    );
    const asked = stopRequests.at(-1) ?? [];
    assert.equal(result.stopped, 1);
    assert.deepEqual(asked, [MEMBER_AGENT, OTHER_AGENT].sort(), "Stop all reached an owner agent.");
    const paused = await status(member.token);
    assert.equal(paused.reason, "paused");
    assert.equal(personAccounts().mayStart(MEMBER_AGENT), false);
    assert.equal(personAccounts().mayStart(OWNER_AGENT), true);
    assert.ok((await overview(ownerToken)).pausedUntil !== null);
    await settings(ownerToken, { mode: "idle" });
    await settings(ownerToken, { mode: "always" });
    assert.equal((await status(member.token)).reason, "allowed", "A new rule did not end the pause.");
    working.clear();
    return { stopped: result.stopped, asked };
  });

  await step("a member agent on a host account moves to the member's own account", () => {
    moves.length = 0;
    current().borrow.reconcile();
    const memberMove = moves.find((move) => move.agentId === MEMBER_AGENT);
    assert.ok(memberMove?.providerAccountId && ownedBy(memberMove.providerAccountId) === member.id);
    assert.equal(
      moves.some((move) => move.agentId === OWNER_AGENT),
      false,
      "An owner agent moved.",
    );
    const otherMove = moves.find((move) => move.agentId === OTHER_AGENT);
    assert.equal(otherMove?.providerAccountId, otherAccount);
    return moves;
  });

  await step("a member cannot remove another person's account, and can remove an own one", async () => {
    const ownerAccount = current().accountStore.list(PROVIDER)[0]?.id;
    const removeOwner = await call(HOST_BORROW_ROUTES.remove, {
      token: member.token,
      body: { provider: PROVIDER, accountId: ownerAccount },
    });
    const removeOther = await call(HOST_BORROW_ROUTES.remove, {
      token: member.token,
      body: { provider: PROVIDER, accountId: otherAccount },
    });
    const last = memberAccounts.at(-1);
    const removeOwn = await call(HOST_BORROW_ROUTES.remove, {
      token: member.token,
      body: { provider: PROVIDER, accountId: last },
    });
    assert.equal(removeOwner.status, 409);
    assert.equal(removeOther.status, 409);
    assert.equal(removeOwn.status, 200, JSON.stringify(removeOwn.body));
    assert.ok(ownerAccount && current().accountStore.get(PROVIDER, ownerAccount), "The owner account was removed.");
    assert.ok(current().accountStore.get(PROVIDER, otherAccount), "Another member's account was removed.");
    assert.equal(current().accountStore.get(PROVIDER, last ?? ""), null, "The own account stayed.");
    assert.equal((await status(member.token)).accounts.length, MAX_PROVIDER_ACCOUNTS - 1);
    return { removeOwner: removeOwner.status, removeOther: removeOther.status, removeOwn: removeOwn.status };
  });

  await step("the owners, pools and rules stay after a restart", async () => {
    const before = current()
      .accountStore.list(PROVIDER)
      .map((account) => [account.id, ownedBy(account.id)]);
    await stopHost();
    host = await startHost();
    const after = current()
      .accountStore.list(PROVIDER)
      .map((account) => [account.id, ownedBy(account.id)]);
    assert.deepEqual(after, before);
    assert.equal(personPoolOn(MEMBER_AGENT, PROVIDER), true);
    assert.equal(accountAllowed(OWNER_AGENT, memberAccounts[0]), false);
    const again = await login(MEMBER);
    assert.equal((await status(again)).accounts.length, MAX_PROVIDER_ACCOUNTS - 1);
    return { accounts: after.length };
  });

  report.passed = true;
} finally {
  await stopHost();
  await rm(root, { recursive: true, force: true });
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  process.stdout.write(`${JSON.stringify({ passed: report.passed, steps: report.steps.length }, null, 2)}\n`);
}
process.exit(report.passed ? 0 : 1);
