import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ChannelPage } from "@codebot/contracts/ipc";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "group-chat-agents-password-1";
const ADA = "ada@example.com";
const ANN = "ann@example.com";
const NAMES = ["Helper", "Nova", "Scout"];
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "group-chat-agents-"));
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { apps: ChildProcess[]; signal?: SignalProcess } = { apps: [] };
const looks: Array<() => Promise<void>> = [];

interface Server {
  id: string;
  kind: string;
  state: string;
}

async function startApp(name: string, account: string) {
  const app = await startOwner(join(runDir, name), account.replace("127.0.0.1", "localhost"), SHELL, {
    CODEBOT_DEV_REMOTE_ROLE: "client",
  });
  running.apps.push(app.child);
  closers.push(() => app.steps.stop());
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  looks.push(async () => {
    say(`--- ${name}\n${(await call<string>("async () => document.body.innerText")).slice(0, 2_500)}`);
  });
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page of ${name} did not start. See ${app.log}.`);
  return {
    call,
    body: () => call<string>("async () => document.body.innerText"),
    press: (label: string) =>
      until(
        `${name}: press ${label}`,
        () =>
          call<boolean>(
            `async (label) => {
              const found = [...document.querySelectorAll("button, [role=button]")].find((e) => !e.disabled && (e.getAttribute("aria-label") === label || e.innerText.trim() === label));
              found?.click();
              return Boolean(found);
            }`,
            label,
          ),
        Boolean,
        75_000,
      ),
    signIn: async (email: string) => {
      const state = await call<{ status: string }>(`async () => window.codebot.auth.getState()`);
      if (state.status !== "signed_in")
        await call(
          `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "", createAccount: false })`,
          { email, password: PASSWORD },
        );
      await until(
        `${name} is signed in`,
        () => call<{ status: string }>(`async () => window.codebot.auth.getState()`),
        (value) => value.status === "signed_in",
      );
    },
    agent: (agentName: string, description: string) =>
      call<{ id: string }>(
        `async ({ agentName, description }) => {
          await window.codebot.agent.createAgent({ name: agentName, description, avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local");
          const agent = (await window.codebot.agent.listAgents("local")).find((entry) => entry.name === agentName);
          return { id: agent.id };
        }`,
        { agentName, description },
      ),
    send: (text: string, options: { recipientAgentId?: string; askAgents?: boolean }, serverId = "local") =>
      call(
        `async ({ text, options, serverId }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [], ...options }, serverId); return true; }`,
        { text, options, serverId },
      ),
    page: (serverId = "local") =>
      call<ChannelPage>(
        `async (serverId) => window.codebot.agent.readChannel({ channelId: "trip" }, serverId)`,
        serverId,
      ),
    open: () =>
      until(
        `${name}: open the chat`,
        () =>
          call<boolean>(
            `async () => { const row = [...document.querySelectorAll(".agent-row")].find((e) => e.innerText.includes("Weekend trip")); (row?.matches("button") ? row : row?.querySelector("button") ?? row)?.click(); return Boolean(row); }`,
          ),
        Boolean,
      ),
  };
}

type App = Awaited<ReturnType<typeof startApp>>;

const chatServer = async (app: App) => {
  const online = (list: Server[]) => list.find((server) => server.kind !== "local" && server.state === "online");
  const list = await until(
    "the chat of Ada is online",
    () => app.call<Server[]>(`async () => window.codebot.servers.list()`),
    (value) => online(value) !== undefined,
  );
  return online(list)?.id ?? "";
};

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell at ${SHELL}.`);
  const [accountPort, signalPort, healthPort, turnPort] = [
    await freePort(),
    await freePort(),
    await freePort(),
    await freePort(),
  ];
  const webhookSecret = secret();
  const service = await startAccountService({
    port: accountPort,
    provider: null,
    clientId: "",
    clientSecret: "",
    dataDir: join(runDir, "account"),
    environment: {
      ACCOUNT_SIGN_UP: "true",
      REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
      REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
      REMOTE_AUTH_WEBHOOK_SECRET: webhookSecret,
    },
  });
  closers.push(() => service.stop());
  running.signal = await startSignal({
    port: signalPort,
    healthPort,
    jwksUrl: `${service.origin}/.well-known/jwks.json`,
    controlPlaneUrl: service.origin,
    sessionSecret: secret(),
    webhookSecret,
    turnSecret: secret(),
    turnHost: "127.0.0.1",
    turnPort,
  });
  const signUp = async (email: string, name: string) => {
    const answer = await api(service.origin, "/v1/auth/password/sign-up", {
      body: { email, password: PASSWORD, name },
    });
    return textField(answer.body, "sessionToken");
  };
  await signUp(ADA, "Ada Owner");
  const annToken = await signUp(ANN, "Ann Guest");

  const host = await startApp("ada", service.origin);
  await host.signIn(ADA);
  const agents: string[] = [];
  for (const name of NAMES) agents.push((await host.agent(name, "Test")).id);
  await host.call(
    `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
  );
  await host.call(
    `async (agents) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId: "trip", draft: { name: "Weekend trip", title: "", instructions: "", members: agents.map((agentId) => ({ agentId })), leadAgentId: agents[0], people: [], talk: "people" } }, "local")`,
    agents,
  );
  await host.call(`async () => { setTimeout(() => location.reload(), 200); return true; }`);
  await sleep(5_000);

  const guest = await startApp("ann", service.origin);
  await guest.signIn(ANN);
  const made = await host.call<{ invites: Array<{ inviteUrl?: string }> }>(
    `async (input) => window.codebot.agent.channelGuests(input, "local")`,
    { channelId: "trip", action: "invite", email: ANN, showEarlier: false },
  );
  await host.call(
    `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "set-agents", mayAskAgents: true }, "local")`,
  );
  const link = new URL(made.invites[0]?.inviteUrl ?? "https://none.invalid/");
  const invite = new URLSearchParams(link.hash.slice(1) || link.search).get("invite");
  const accepted = await api(service.origin, "/v2/remote/invites/accept", { token: annToken, body: { token: invite } });
  if (accepted.status !== 200) throw new Error(`The invitation was not accepted: ${accepted.status}`);
  const door = await chatServer(guest);
  await host.open();
  await guest.open();

  const answers = (page: ChannelPage) =>
    page.messages
      .filter((entry) => entry.author.kind === "agent" && entry.message.text.startsWith("E2E claude reply"))
      .map((entry) => entry.author.name);
  const grown = async (label: string, before: number, count: number) => {
    const own = await until(
      label,
      () => host.page(),
      (page) => answers(page).length >= before + count,
    );
    const seen = await until(
      `${label} (guest)`,
      () => guest.page(door),
      (page) => answers(page).length >= before + count,
    );
    checks.add(`${label}: the host sees ${count}`, answers(own).length === before + count, answers(own));
    checks.add(`${label}: the guest sees ${count}`, answers(seen).length === before + count, answers(seen));
    return before + count;
  };

  await host.send("Hello Ann", {});
  await sleep(4_000);
  checks.add("a message between people starts no agent", answers(await host.page()).length === 0);
  const mentioned = agents[1] ?? "";
  let total = await grown(
    "a mention",
    0,
    await host.send("@Nova what is the plan?", { recipientAgentId: mentioned }).then(() => 1),
  );
  await host.send("@everyone introduce yourselves", {});
  total = await grown("a question to all", total, NAMES.length);
  await guest.send("@everyone and what do you do?", {}, door);
  total = await grown("a question of the guest to all", total, NAMES.length);
  await host.send("Who can help us?", { askAgents: true });
  await until(
    "Ask agents",
    () => host.page(),
    (page) => answers(page).length > total,
  );
  checks.add("Ask agents gets an answer", true);
  for (const app of [host, guest])
    await until(
      "the answer is on the screen",
      () => app.body(),
      (text) => text.includes("E2E claude reply"),
    );
  checks.add("both screens show the answers", true);

  await guest.send("@Scout [claude silent] say nothing", { recipientAgentId: agents[2] ?? "" }, door);
  const failed = await until(
    "the guest sees that Scout did not answer",
    () => guest.page(door),
    (page) => page.agentStates?.some((state) => state.state === "failed") === true,
  );
  checks.add("the person who asked may try again", failed.agentStates?.[0]?.retry === true, failed.agentStates);
  const shown = await until(
    "the guest screen",
    () => guest.body(),
    (text) => text.includes("Scout did not answer."),
  );
  checks.add("the guest screen has Try again", shown.includes("Try again"));
  const own = await until(
    "the host screen",
    () => host.body(),
    (text) => text.includes("with no answer."),
  );
  checks.add("the host screen has Try again", own.includes("Try again"));
}

let code = 1;
try {
  await main();
  code = (await checks.writeReport("group-chat-agents")) ? 0 : 1;
} catch (error) {
  for (const check of checks.list.filter((entry) => !entry.passed))
    say(`  ${check.name}: ${JSON.stringify(check.detail)}`);
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  for (const look of looks) await look().catch(() => undefined);
} finally {
  for (const child of running.apps) {
    try {
      if (child.pid) process.kill(-child.pid, "SIGTERM");
    } catch {}
  }
  if (running.signal) await stopSignal(running.signal);
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);
