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
const CANARY = "canary-7f3a-private-note";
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
    point: (selector: string, text = "") =>
      until(
        `${name}: point at ${text || selector}`,
        () =>
          call<string>(
            `async ({ selector, text }) => {
              const found = [...document.querySelectorAll(selector)].find((e) => !text || e.getAttribute("aria-label") === text || e.innerText.trim() === text || e.innerText.trim().startsWith(text + "\\n"));
              if (!found) return "missing";
              if (found.disabled) return "off";
              found.scrollIntoView({ block: "nearest" });
              await new Promise((done) => setTimeout(done, 300));
              const box = found.getBoundingClientRect();
              const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
              const hit = document.elementFromPoint(x, y);
              if (!hit || !found.contains(hit)) return "covered by " + (hit ? hit.tagName + "." + hit.className : "nothing");
              for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click"]) {
                const init = { bubbles: true, cancelable: true, composed: true, view: window, clientX: x, clientY: y, button: 0, buttons: type.endsWith("down") ? 1 : 0, pointerId: 1, pointerType: "mouse", isPrimary: true };
                hit.dispatchEvent(type.startsWith("pointer") ? new PointerEvent(type, init) : new MouseEvent(type, init));
              }
              return "ok";
            }`,
            { selector, text },
          ),
        (value) => value === "ok" || value.startsWith("covered"),
        30_000,
      ),
    read: (selector: string) =>
      call<string[]>(
        `async (selector) => [...document.querySelectorAll(selector)].map((e) => (e.innerText ?? "").trim())`,
        selector,
      ),
    fill: (selector: string, text: string) =>
      call<boolean>(
        `async ({ selector, text }) => {
          const field = document.querySelector(selector);
          if (!field) return false;
          const proto = field instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
          Object.getOwnPropertyDescriptor(proto, "value").set.call(field, text);
          field.dispatchEvent(new Event("input", { bubbles: true }));
          field.dispatchEvent(new Event("change", { bubbles: true }));
          return true;
        }`,
        { selector, text },
      ),
    openChat: () =>
      until(
        `the chat is in the sidebar of ${name}`,
        () =>
          call<boolean>(
            `async () => { const row = [...document.querySelectorAll(".agent-row")].find((e) => e.innerText.includes("Weekend trip")); (row?.matches("button") ? row : row?.querySelector("button") ?? row)?.click(); return Boolean(row); }`,
          ),
        Boolean,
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
    agent: (agentName: string, description: string, provider?: string) =>
      call<{ id: string }>(
        `async ({ agentName, description, provider }) => {
          await window.codebot.agent.createAgent({ name: agentName, description, avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello", ...(provider ? { provider } : {}) }, "local");
          const agent = (await window.codebot.agent.listAgents("local")).find((entry) => entry.name === agentName);
          return { id: agent.id };
        }`,
        { agentName, description, provider: provider ?? null },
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

  let host = await startApp("ada", service.origin);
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
  const nova = await guest.agent("Nova", `Test ${CANARY}`);
  const kim = await guest.agent("Kim", "Test", "kimi").catch((error: unknown) => String(error));
  say(`An agent of another AI: ${JSON.stringify(kim)}`);
  // Nova has an own photo: the other people must see it, not a drawn shape.
  await guest.call(
    `async (agentId) => { const bytes = Uint8Array.from(atob("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg=="), (c) => c.charCodeAt(0)); await window.codebot.agent.setAvatar({ agentId, image: { mimeType: "image/png", bytes } }, "local"); return true; }`,
    nova.id,
  );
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

  await guest.openChat();
  await guest
    .press("Show the people in this chat")
    .catch(() => guest.call(`async () => document.querySelector(".group-people-button")?.click()`));
  checks.add("real click: Bring my agent", (await guest.point("button", "Bring my agent")) === "ok");
  const dialog = await until(
    "the window to bring an agent",
    () => guest.body(),
    (text) => text.includes("Bring your agent into this chat") && text.includes("Choose an agent"),
  );
  checks.add("the window says that the agent only talks", dialog.includes("Your agent only talks here."));
  checks.add("the window says what is missing", dialog.includes("Choose an agent first."), dialog.slice(-300));
  checks.add(
    "real click: the field of the agents",
    (await guest.point(".visiting-select .ui-select-trigger")) === "ok",
  );
  const list = await until(
    "the list of the agents",
    () => guest.read(".ui-select-content [role=option]"),
    (rows) => rows.length > 0,
    15_000,
  ).catch((): string[] => []);
  checks.add("the list shows Nova", list.includes("Nova"), list);
  if (typeof kim !== "string")
    checks.add(
      "the list shows why Kim cannot come",
      list.some((row) => row.startsWith("Kim") && row.includes("it does not use Claude or Codex")),
      list,
    );
  const chosen = await guest.point(".ui-select-content [role=option]", "Nova");
  checks.add("real click: Nova in the list is in front of the window", chosen === "ok", chosen);
  const field = await until(
    "the field shows Nova",
    () => guest.read(".visiting-select .ui-select-trigger"),
    (rows) => rows[0] === "Nova",
    10_000,
  ).catch(() => ["not chosen"]);
  checks.add("the field shows the chosen agent", field[0] === "Nova", field);
  await guest.fill(".visiting-dialog textarea", BRIEF);
  checks.add("real click: Bring agent", (await guest.point(".visiting-dialog button", "Bring agent")) === "ok");
  await until(
    "the people list shows Nova",
    () => guest.body(),
    (text) => text.includes("Nova") && text.includes("0 of 40 answers today"),
  );
  checks.add("the people list shows Nova as your agent", (await guest.body()).includes("Your agent"));
  const brought = await guest.visiting({ channelId: "trip", action: "list" }, door);
  const novaHere = brought.agents[0]?.agentId ?? "";
  checks.add(
    "Nova is in the chat as the agent of Ann, with her text",
    brought.agents[0]?.mine?.dailyLimit === 40 && brought.agents[0]?.mine?.brief === BRIEF,
    brought.agents,
  );

  say(
    `The servers of Ada: ${await host
      .call<string>(
        `async () => JSON.stringify((await window.codebot.servers.list()).map((s) => [s.kind, s.active, s.state, (s.compatibility?.capabilities ?? []).includes("visiting-agents-v1")]))`,
      )
      .catch(String)}`,
  );
  await host.openChat().catch((error: unknown) => say(`  ${String(error)}`));
  await host
    .press("Show the people in this chat")
    .catch(() => host.call(`async () => document.querySelector(".group-people-button")?.click()`))
    .catch((error: unknown) => say(`  ${String(error)}`));
  const hostList = await until(
    "Ada sees Nova in the people list",
    () => host.body(),
    (text) => text.includes("Nova") && text.includes("Ann Guest’s agent"),
    30_000,
  ).catch(() => "");
  checks.add("the owner sees Nova with the name of its owner", hostList !== "", (await host.body()).slice(-500));
  const loaded = async (app: App, serverId: string) => {
    const url = (await app.visiting({ channelId: "trip", action: "list" }, serverId)).agents[0]?.look?.avatarUrl ?? "";
    const width = await app.call<number>(
      `async (url) => new Promise((done) => { const image = new Image(); image.onload = () => done(image.naturalWidth); image.onerror = () => done(0); image.src = url; })`,
      url,
    );
    return { url, width };
  };
  const atHost = await loaded(host, "local");
  checks.add("the computer of the chat shows the photo of Nova", atHost.width === 2, atHost);
  const atGuest = await loaded(guest, door);
  checks.add("a guest of the chat gets the photo of Nova", atGuest.width === 2, atGuest);
  checks.add("the owner sees the switch", (await host.body()).includes("May bring their own agents"));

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
  checks.add(
    "the description of the agent did not reach the AI",
    !guest.claude().slice(before.ann).join("\n").includes(CANARY),
  );

  checks.add("real click: Settings of Nova", (await guest.point("button", "Settings of Nova")) === "ok");
  await until(
    "the settings of Nova",
    () => guest.body(),
    (text) => text.includes("Nova in this chat") && text.includes("Pause answers"),
  );
  const paused = await guest.point(
    ".visiting-dialog .ui-switch, .visiting-dialog [role=switch], .visiting-dialog label",
    "Pause answers",
  );
  await guest.fill(".visiting-dialog .visiting-limit", "30");
  checks.add("real click: Save", (await guest.point(".visiting-dialog button", "Save")) === "ok", paused);
  const pausedChat = await until(
    "Nova is paused",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents[0]?.state === "paused",
    30_000,
  ).catch(() => null);
  checks.add("the owner of the agent pauses it and changes the limit in the window", pausedChat !== null, paused);
  const mine = (await guest.visiting({ channelId: "trip", action: "list" }, door)).agents[0]?.mine;
  checks.add("the new limit is saved", mine?.dailyLimit === 30 && mine.paused, mine);
  await host.write("trip", "@Nova are you paused?");
  await sleep(8_000);
  checks.add("a paused agent does not answer", (await host.answers("trip")).length === 1);
  const waits = await host.visiting({ channelId: "trip", action: "list" });
  checks.add("the question waits while the agent is paused", waits.agents[0]?.waiting === 1, waits.agents);
  checks.add("the chat says that Nova is paused", (await host.body()).includes("Nova is paused by Ann Guest"));
  await guest.visiting({ channelId: "trip", action: "set", agentId: novaHere, paused: false }, door);
  await until(
    "the answer after the pause",
    () => host.answers("trip"),
    (list) => list.length === 2,
  );
  checks.add("the question gets its answer after the pause", true);

  await guest.visiting({ channelId: "trip", action: "set", agentId: novaHere, dailyLimit: 1 }, door);
  await host.write("trip", "@Nova and on Sunday?");
  const limited = await until(
    "the limit",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents[0]?.state === "limit",
  );
  checks.add("after the daily limit the question waits", limited.agents[0]?.waiting === 1, limited.agents);
  await sleep(5_000);
  checks.add("no answer over the limit", (await host.answers("trip")).length === 2);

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
  checks.add("the count stays after a restart", kept.agents[0]?.mine?.usedToday === 2, kept.agents);
  await guest.visiting({ channelId: "trip", action: "set", agentId: novaHere, dailyLimit: 40 }, door);
  await until(
    "the waiting question gets its answer",
    () => host.answers("trip"),
    (list) => list.length === 3,
  );
  checks.add("the waiting question gets its answer after the restart", true);

  await host.quit();
  host = await startApp("ada", service.origin);
  await host.signIn(ADA);
  door = await chatServer(guest);
  const afterHost = await until(
    "Nova is ready after the restart of the chat's computer",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents[0]?.state === "ready",
    150_000,
  ).catch(() => null);
  checks.add(
    "the agent stays in the chat after the chat's computer restarts",
    afterHost?.agents[0]?.agentId === novaHere,
  );
  await host.write("trip", "@Nova are you back?");
  await until(
    "the answer after the restart of the chat's computer",
    () => host.answers("trip"),
    (list) => list.length === 4,
    150_000,
  );
  checks.add("the agent answers after the chat's computer restarts", true);

  await guest.openChat();
  await guest
    .press("Show the people in this chat")
    .catch(() => guest.call(`async () => document.querySelector(".group-people-button")?.click()`));
  await until(
    "the people list of Ann shows Nova again",
    () => guest.body(),
    (text) => text.includes("answers today"),
    150_000,
  );
  checks.add("real click: Remove Nova", (await guest.point("button", "Remove Nova from this chat")) === "ok");
  await sleep(500);
  checks.add(
    "real click: confirm",
    (await guest.point(".group-person-confirm button", "Remove Nova from this chat")) === "ok",
  );
  const taken = await until(
    "Nova left",
    () => host.visiting({ channelId: "trip", action: "list" }),
    (chat) => chat.agents.length === 0,
    30_000,
  ).catch(() => null);
  checks.add("the owner of the agent removes it in the window", taken !== null);

  const again = await guest.visiting(bring, door);
  checks.add("Ann brings Nova again", again.agents.length === 1, again.agents);
  const off = await host.visiting({ channelId: "trip", action: "trust", memberId: annId, mayBring: false });
  checks.add("the switch off removes the agents of Ann", off.agents.length === 0 && !off.trusted.includes(annId), off);
  const closed = await until(
    "Ann may not bring agents",
    () => guest.visiting({ channelId: "trip", action: "list" }, door),
    (chat) => !chat.mayBring && chat.agents.length === 0,
    30_000,
  ).catch(() => null);
  checks.add("Ann sees that she may not bring agents", closed !== null);
  await until(
    "the button is gone",
    () => guest.body(),
    (text) => !text.includes("Bring my agent"),
    30_000,
  ).then(
    () => checks.add("the button Bring my agent is gone", true),
    () => checks.add("the button Bring my agent is gone", false),
  );
  await host.write("trip", "@Nova are you there?");
  await sleep(8_000);
  checks.add("an agent that the switch removed is quiet", (await host.answers("trip")).length === 4);

  await host.visiting({ channelId: "trip", action: "trust", memberId: annId, mayBring: true });
  const third = await guest.visiting(bring, door);
  const removed = await host.visiting({
    channelId: "trip",
    action: "remove",
    agentId: third.agents[0]?.agentId ?? "",
  });
  checks.add("the chat owner removes the agent at once", removed.agents.length === 0);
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
