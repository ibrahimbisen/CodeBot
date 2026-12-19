import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { VisitingAgents, VisitingAgentsInput } from "@codebot/contracts/visiting-agents";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "visiting-agents-password-1";
const ADA = "ada@example.com";
const ANN = "ann@example.com";
const BRIEF = "Ann is free after 14:00.";
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "visiting-agents-"));
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { apps: ChildProcess[]; signal?: SignalProcess } = { apps: [] };
const looks: Array<() => Promise<void>> = [];

interface Launch {
  launch?: boolean;
  persistent?: boolean;
  hasMcpConfig?: boolean;
  args?: string[];
}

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
  const visiting = (input: VisitingAgentsInput, serverId = "local") =>
    call<VisitingAgents>(`async ({ input, serverId }) => window.codebot.agent.channelVisitingAgents(input, serverId)`, {
      input,
      serverId,
    });
  return {
    call,
    visiting,
    body: () => call<string>("async () => document.body.innerText"),
    refused: (input: VisitingAgentsInput, serverId: string) =>
      visiting(input, serverId).then(
        () => "",
        (error: unknown) => String(error),
      ),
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
    write: (channelId: string, text: string, serverId = "local") =>
      call(
        `async ({ channelId, text, serverId }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId, text, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, serverId); return true; }`,
        { channelId, text, serverId },
      ),
    answers: (channelId: string, serverId = "local") =>
      call<string[]>(
        `async ({ channelId, serverId }) => (await window.codebot.agent.readChannel({ channelId }, serverId)).messages.filter((entry) => entry.author.id.startsWith("visiting:")).map((entry) => entry.author.name + ": " + entry.message.text)`,
        { channelId, serverId },
      ),
    claude: () => {
      const file = join(runDir, name, "claude.jsonl");
      return existsSync(file) ? readFileSync(file, "utf8").split("\n").filter(Boolean) : [];
    },
    quit: async () => {
      const gone = new Promise((done) => app.child.once("exit", done));
      if (app.child.pid) process.kill(-app.child.pid, "SIGTERM");
      await Promise.race([gone, sleep(15_000)]);
      running.apps = running.apps.filter((child) => child !== app.child);
    },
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
  await host.agent("Helper", "Test");
  await host.call(
    `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
  );
  await host.call(
    `async () => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId: "trip", draft: { name: "Weekend trip", title: "", instructions: "", members: [], leadAgentId: null, people: [], talk: "people" } }, "local")`,
  );
  await host.call(`async () => { setTimeout(() => location.reload(), 200); return true; }`);
  await sleep(5_000);

  let guest = await startApp("ann", service.origin);
  await guest.signIn(ANN);
  const nova = await guest.agent("Nova", "Test");
  const made = await host.call<{ invites: Array<{ inviteUrl?: string }> }>(
    `async (input) => window.codebot.agent.channelGuests(input, "local")`,
    { channelId: "trip", action: "invite", email: ANN, showEarlier: false },
  );
  const link = new URL(made.invites[0]?.inviteUrl ?? "https://none.invalid/");
  const invite = new URLSearchParams(link.hash.slice(1) || link.search).get("invite");
  const accepted = await api(service.origin, "/v2/remote/invites/accept", { token: annToken, body: { token: invite } });
  if (accepted.status !== 200) throw new Error(`The invitation was not accepted: ${accepted.status}`);
  let door = await chatServer(guest);

  const bring: VisitingAgentsInput = {
    channelId: "trip",
    action: "bring",
    localAgentId: nova.id,
    brief: BRIEF,
    dailyLimit: 40,
  };
  checks.add("off by default: Ann cannot bring an agent", (await guest.refused(bring, door)) !== "");
  const guests = await host.call<{ guests: Array<{ memberId: string }> }>(
    `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "list" }, "local")`,
  );
  const annId = guests.guests[0]?.memberId ?? "";
  checks.add(
    "a guest cannot trust themselves",
    (await guest.refused({ channelId: "trip", action: "trust", memberId: annId, mayBring: true }, door)) !== "",
  );
  await host.visiting({ channelId: "trip", action: "trust", memberId: annId, mayBring: true });

  await until(
    "the chat is in the sidebar of Ann",
    () =>
      guest.call<boolean>(
        `async () => { const row = [...document.querySelectorAll(".agent-row")].find((e) => e.innerText.includes("Weekend trip")); (row?.matches("button") ? row : row?.querySelector("button") ?? row)?.click(); return Boolean(row); }`,
      ),
    Boolean,
  );
  await guest
    .press("Show the people in this chat")
    .catch(() => guest.call(`async () => document.querySelector(".group-people-button")?.click()`));
  await guest.press("Bring my agent");
  const dialog = await until(
    "the window to bring an agent",
    () => guest.body(),
    (text) => text.includes("Bring your agent into this chat"),
  );
  checks.add("the window says that the agent only talks", dialog.includes("Your agent only talks here."));
  await guest.press("Cancel");
  const brought = await guest.visiting(bring, door);
  const novaHere = brought.agents[0]?.agentId ?? "";
  checks.add("Nova is in the chat as the agent of Ann", brought.agents[0]?.mine?.dailyLimit === 40, brought.agents);
  await until(
    "the people list shows Nova",
    () => guest.body(),
    (text) => text.includes("Nova") && text.includes("0 of 40 answers today"),
  );
  checks.add("the people list shows Nova as your agent", (await guest.body()).includes("Your agent"));

  const before = { ann: guest.claude().length, ada: host.claude().length };
  await host.write("trip", "@Nova when is Ann free?");
  const answers = await until(
    "Nova answers",
    () => host.answers("trip"),
    (list) => list.length === 1,
  );
  checks.add(
    "the answer names the owner of the agent",
    answers[0]?.startsWith("Nova, Ann Guest’s agent: ") === true,
    answers,
  );
  const launches = guest
    .claude()
    .slice(before.ann)
    .map((line): Launch => JSON.parse(line))
    .filter((entry) => entry.launch);
  say(JSON.stringify(launches));
  const turn = launches.find((entry) => entry.persistent === false);
  const toolsAt = turn?.args?.findIndex((arg) => arg === "--tools" || arg.startsWith("--tools=")) ?? -1;
  const tools = turn?.args?.[toolsAt]?.includes("=") ? turn.args[toolsAt]?.slice(8) : turn?.args?.[toolsAt + 1];
  checks.add("the AI ran on the computer of Ann, with no tools", toolsAt >= 0 && tools === "", launches);
  checks.add("the AI of Ada did not run", host.claude().length === before.ada, host.claude().length - before.ada);
  checks.add("Ann sees the answer", (await guest.answers("trip", door)).length === 1);

  await guest.visiting({ channelId: "trip", action: "set", agentId: novaHere, dailyLimit: 1 }, door);
  await host.write("trip", "@Nova and on Sunday?");
  const limited = await until(
    "the limit",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents[0]?.state === "limit",
  );
  checks.add("after the daily limit the question waits", limited.agents[0]?.waiting === 1, limited.agents);
  await sleep(5_000);
  checks.add("no answer over the limit", (await host.answers("trip")).length === 1);

  await guest.quit();
  const offline = await until(
    "Nova is offline",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents[0]?.state === "offline",
    150_000,
  );
  checks.add("the chat shows that the computer of Ann is off", offline.agents[0]?.waiting === 1, offline.agents);
  guest = await startApp("ann", service.origin);
  await guest.signIn(ANN);
  door = await chatServer(guest);
  const kept = await guest.visiting({ channelId: "trip", action: "list" }, door);
  checks.add("the count stays after a restart", kept.agents[0]?.mine?.usedToday === 1, kept.agents);
  await guest.visiting({ channelId: "trip", action: "set", agentId: novaHere, dailyLimit: 40 }, door);
  await until(
    "the waiting question gets its answer",
    () => host.answers("trip"),
    (list) => list.length === 2,
  );
  checks.add("the waiting question gets its answer after the restart", true);

  const removed = await host.visiting({ channelId: "trip", action: "remove", agentId: novaHere });
  checks.add("the chat owner removes the agent at once", removed.agents.length === 0);
  await host.write("trip", "@Nova are you there?");
  await sleep(8_000);
  checks.add("a removed agent is quiet", (await host.answers("trip")).length === 2);
  const home = await until(
    "Ann's app forgets it",
    () => guest.visiting({ channelId: "trip", action: "list" }, door),
    (chat) => chat.agents.length === 0,
  );
  checks.add("Ann may bring an agent again", home.mayBring);
}

let code = 1;
try {
  await main();
  code = (await checks.writeReport("visiting-agents")) ? 0 : 1;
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
