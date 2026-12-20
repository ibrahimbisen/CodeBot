import { Database } from "bun:sqlite";
import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type {
  ChannelInvitations,
  ChannelInvitationsInput,
  ChatInvitationList,
} from "@codebot/contracts/chat-invitations";
import type { ChannelGuests, ChannelSummary } from "@codebot/contracts/ipc";
import { generateAccountKeys } from "../apps/auth-api/src/bun/keys";
import { api, Checks, freePort, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "chat-invitation-password-1";
const ADA = "ada@example.com";
const ANN = "ann@example.com";
const BOB = "bob@example.com";
const DAY_MS = 86_400_000;
const HOST_SHELL = process.env.CODEBOT_E2E_HOST_SHELL_BIN || SHELL;
const GUEST_SHELL = process.env.CODEBOT_E2E_GUEST_SHELL_BIN || SHELL;
const oldHost = process.env.CODEBOT_E2E_HOST_SHELL_BIN !== undefined;
const oldGuest = process.env.CODEBOT_E2E_GUEST_SHELL_BIN !== undefined;
const oldService = process.env.CODEBOT_E2E_ACCOUNT_ROOT !== undefined;
const opening = process.env.CODEBOT_E2E_CASE === "opening";
const settings = process.env.CODEBOT_E2E_CASE === "settings";
const newGuest = !oldGuest;
const mode = oldService ? "old-service" : oldHost ? "old-host" : oldGuest ? "old-guest" : "new";
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "two-apps-"));
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { apps: ChildProcess[]; signal?: SignalProcess } = { apps: [] };
const looks: Array<() => Promise<void>> = [];
const times: Record<string, number> = {};

interface Server {
  id: string;
  kind: string;
  state: string;
  guestChat?: unknown;
}

async function startApp(name: string, account: string, shell: string) {
  const app = await startOwner(join(runDir, name), account.replace("127.0.0.1", "localhost"), shell, {
    CODEBOT_DEV_REMOTE_ROLE: "client",
  });
  running.apps.push(app.child);
  looks.push(async () => {
    const page = await app.steps.run<string>("async () => document.body.innerText", null, 5_000);
    say(`--- ${name}\n${page.slice(0, 2_500)}`);
  });
  closers.push(() => app.steps.stop());
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page of ${name} did not start. See ${app.log}.`);
  const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 60_000);
  const failure = (source: string, arg?: unknown) =>
    call<string>(`async (arg) => (${source})(arg).then(() => "", (error) => String(error?.message ?? error))`, arg);
  const text = (selector: string) =>
    call<string>(`async (s) => [...document.querySelectorAll(s)].map((e) => e.innerText).join(" | ")`, selector);
  const press = async (label: string, scope = "body") => {
    await until(
      `${name}: press ${label}`,
      () =>
        call<boolean>(
          `async ({ label, scope }) => {
            const found = [...document.querySelectorAll(scope + " button, " + scope + " [role=button], " + scope + " [role=menuitem]")]
              .find((e) => !e.disabled && e.getAttribute("aria-disabled") !== "true" && e.getAttribute("aria-busy") !== "true" && (e.getAttribute("aria-label") === label || e.innerText.trim() === label));
            found?.click();
            return Boolean(found);
          }`,
          { label, scope },
        ),
      Boolean,
      20_000,
    );
  };
  const type = (value: string, enter: boolean) =>
    call(
      `async ({ value, enter }) => {
        const field = document.querySelector(".group-people-dialog input[type=search]");
        field.focus();
        field.value = value;
        field.dispatchEvent(new InputEvent("input", { bubbles: true }));
        await new Promise((done) => setTimeout(done, 300));
        if (enter) field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      }`,
      { value, enter },
    );
  const signIn = async (email: string) => {
    await call(
      `async ({ email, password }) => window.codebot.auth.passwordSignIn({ email, password, name: "", createAccount: false })`,
      { email, password: PASSWORD },
    );
    await until(
      `${name} is signed in`,
      () => call<{ status: string }>(`async () => window.codebot.auth.getState()`),
      (state) => state.status === "signed_in",
    );
  };
  const write = (channelId: string, message: string, serverId = "local") =>
    call(
      `async ({ channelId, message, serverId }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId, text: message, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, serverId); return true; }`,
      { channelId, message, serverId },
    );
  const read = (channelId: string, serverId = "local") =>
    call<string>(
      `async ({ channelId, serverId }) => JSON.stringify(await window.codebot.agent.readChannel({ channelId }, serverId))`,
      { channelId, serverId },
    );
  const quit = async () => {
    const gone = new Promise((done) => app.child.once("exit", done));
    if (app.child.pid) process.kill(-app.child.pid, "SIGTERM");
    await Promise.race([gone, sleep(15_000)]);
    running.apps = running.apps.filter((child) => child !== app.child);
  };
  const freeze = (on: boolean) => app.child.pid && process.kill(-app.child.pid, on ? "SIGSTOP" : "SIGCONT");
  return { call, failure, text, press, type, signIn, write, read, quit, freeze, log: app.log };
}

type App = Awaited<ReturnType<typeof startApp>>;

const cards = (app: App) => app.call<ChatInvitationList>(`async () => window.codebot.chatInvitations.list()`);
const servers = (app: App) => app.call<Server[]>(`async () => window.codebot.servers.list()`);
const saveChat = (app: App, channelId: string, name: string) =>
  app.call(
    `async ({ channelId, name }) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId, draft: { name, title: "", instructions: "", members: [], leadAgentId: null, people: [], talk: "people" } }, "local")`,
    { channelId, name },
  );

const OPENING = "Opening the chat…";

async function openingCase(
  host: App,
  guest: App,
  annId: string,
  startHost: () => Promise<App>,
  startGuest: () => Promise<App>,
): Promise<void> {
  const screen = (app: App) => app.text("body");
  const shows = async (label: string, ok: (value: string) => boolean, ms: number) => {
    const started = Date.now();
    const value = await until(label, () => screen(guest), ok, ms);
    times[label] = Date.now() - started;
    checks.add(label, !value.includes(OPENING), value.slice(0, 300));
  };
  const agentId = await host.call<string>(
    `async () => (await window.codebot.agent.listAgents("local")).find((agent) => agent.name === "Helper").id`,
  );
  await host.call(
    `async (agentId) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId: "busy", draft: { name: "Busy products", title: "", instructions: "", members: [{ agentId }], leadAgentId: agentId, people: [], talk: "people" } }, "local")`,
    agentId,
  );
  await host.call(
    `async (agentId) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "busy", text: "[claude long] work", recipientAgentId: agentId, replyToMessageId: null, attachmentDraftIds: [] }, "local")`,
    agentId,
  );
  await host.call(
    `async (userId) => window.codebot.agent.channelInvitations({ channelId: "busy", action: "invite", userId, showEarlier: false }, "local")`,
    annId,
  );
  const sidebar = () => guest.text(".sidebar-invitation-card");
  await until("the card", sidebar, (value) => value.includes("Busy products"), 75_000);
  await guest.press("Accept", ".sidebar-invitation-card");
  const refusal = (value: string) =>
    newGuest ? value.includes("Ada Owner’s Mac has not let you in yet.") : value.includes(OPENING);
  if (!newGuest) {
    await until("the old app waits", () => screen(guest), refusal, 30_000);
    await sleep(40_000);
    const still = await screen(guest);
    checks.add("the old app stays on the spinner without an end", still.includes(OPENING), still);
    return;
  }
  await shows("a working agent: the screen says who has not let the person in", refusal, 30_000);
  const listed = await host.call<ChannelInvitations>(
    `async () => window.codebot.agent.channelInvitations({ channelId: "busy", action: "list" }, "local")`,
  );
  if (!oldHost)
    checks.add("the inviter sees the waiting person", listed.invites[0]?.state === "joined", listed.invites);
  await host.call(
    `async () => { const page = await window.codebot.agent.readChannel({ channelId: "busy" }, "local"); const task = page.tasks.find((entry) => ["queued", "running", "waiting"].includes(entry.state)); return window.codebot.agent.channelCommand({ type: "stop", operationId: crypto.randomUUID(), channelId: "busy", taskId: task.id, recipientAgentId: null }, "local"); }`,
  );
  const composer = () =>
    guest.call<boolean>(
      `async () => document.querySelector(".guest-chat-offline") === null && document.querySelector(".channel-empty.group-removed") === null && document.querySelector(".group-people-button") !== null`,
    );
  const opens = async (label: string, ms = 90_000) => {
    const started = Date.now();
    await until(label, composer, Boolean, ms);
    times[label] = Date.now() - started;
    checks.add(label, true, times[label]);
  };
  await opens("the agent stops: the chat opens by itself");
  await host.write("busy", "hello from Ada");
  const hello = (value: string) => value.includes("hello from Ada");
  await shows("the new message shows", hello, 30_000);

  const openRow = () =>
    until(
      "the row of the chat",
      () =>
        guest.call<boolean>(
          `async () => { const row = document.querySelector(".channel-row"); row?.click(); return row !== null && row.getAttribute("aria-pressed") === "true"; }`,
        ),
      Boolean,
      60_000,
    );
  await host.quit();
  const away = (value: string) => value.includes("Mac is offline.");
  await shows("the host goes away: the messages stay", (value) => away(value) && hello(value), 90_000);
  checks.add(
    "the row has the offline sign",
    await guest.call<boolean>(`async () => document.querySelector(".sidebar-guest-chat-offline") !== null`),
  );
  await guest.quit();
  guest = await startGuest();
  await openRow();
  await shows("a start while the host is off: the screen says offline", away, 30_000);
  await guest.press("Try again", ".channel-empty");
  await sleep(2_000);
  checks.add(
    "Try again does not bring the spinner back",
    !(await screen(guest)).includes(OPENING),
    await screen(guest),
  );
  host = await startHost();
  await opens("the host is back: the chat opens by itself", 120_000);
  await shows("the messages are back", hello, 30_000);

  await guest.quit();
  host.freeze(true);
  guest = await startGuest();
  await openRow();
  await shows(
    "the host does not answer: the screen says so",
    (value) => away(value) || value.includes("does not answer."),
    40_000,
  );
  host.freeze(false);
  await opens("the host answers again: the chat opens by itself", 120_000);

  guest.freeze(true);
  await sleep(75_000);
  guest.freeze(false);
  await opens("this computer slept: the chat is open", 60_000);
  await host.write("busy", "after the sleep");
  await shows("a message after the sleep shows", (value) => value.includes("after the sleep"), 60_000);

  await host.call(
    `async () => { const list = await window.codebot.agent.channelGuests({ channelId: "busy", action: "list" }, "local"); return window.codebot.agent.channelGuests({ channelId: "busy", action: "remove", memberId: list.guests[0].memberId }, "local"); }`,
  );
  await until(
    "a removed person: no spinner",
    () => screen(guest),
    (value) => !hello(value) && !value.includes(OPENING),
    75_000,
  );
  checks.add("a removed person: no spinner", true, await screen(guest));
}

async function settingsCase(second: App): Promise<void> {
  await second.signIn(ADA);
  const [remote] = await until(
    "the other computer of Ada is online",
    async () => (await servers(second)).filter((server) => server.kind !== "local" && server.state === "online"),
    (list) => list.length > 0,
    120_000,
  );
  if (!remote) throw new Error("No joined server.");
  const refresh = `async (id) => window.codebot.servers.refreshIdentity(id)`;
  const refused = await second.failure(refresh, remote.id);
  checks.add("the server settings read the identity of the other computer", refused === "", refused);
  const open = (label: string, selector: string) =>
    until(
      label,
      () =>
        second.call<boolean>(
          `async (selector) => {
            const [list, name] = selector.split("|");
            const found = [...document.querySelectorAll(list)].find((e) => !name || e.innerText.trim().startsWith(name));
            const at = { bubbles: true, cancelable: true, button: 0, pointerType: "mouse" };
            found?.dispatchEvent(new PointerEvent("pointerdown", at));
            found?.dispatchEvent(new PointerEvent("pointerup", at));
            found?.click();
            return Boolean(found);
          }`,
          selector,
        ),
      Boolean,
      20_000,
    );
  await second.call(`async (id) => window.codebot.servers.select(id)`, remote.id);
  await sleep(4_000);
  await second.call(
    `async () => document.querySelector(".window-rail-server button, button.window-rail-server")?.setAttribute("data-e2e", "server")`,
  );
  await second.call(
    `async () => document.querySelector("[data-e2e=server]")?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 40, clientY: 400 }))`,
  );
  await sleep(1_000);
  say(
    await second.call<string>(
      `async () => [...document.querySelectorAll("[role^=menuitem]")].map((e) => e.innerText.trim()).join(" | ")`,
    ),
  );
  await open("the server settings", "[role=menuitem]|Server settings");
  const labels = await until(
    "the sections",
    () =>
      second.call<string[]>(
        `async () => [...document.querySelectorAll(".settings-modal-nav [role=tab], .settings-modal-nav button")].map((e) => e.innerText.trim()).filter(Boolean)`,
      ),
    (list) => list.length > 3,
    30_000,
  );
  say(`sections: ${labels.join(", ")}`);
  for (const label of labels) {
    await second.call(
      `async (label) => [...document.querySelectorAll(".settings-modal-nav [role=tab], .settings-modal-nav button")].find((e) => e.innerText.trim() === label)?.click()`,
      label,
    );
    await sleep(3_000);
    const alerts = await second.text("[role=alert]");
    checks.add(`server settings, ${label}: no error`, alerts === "", alerts);
  }
  const state = (await servers(second)).find((server) => server.id === remote.id)?.state;
  checks.add("the connection stays up", state === "online", state);
}

async function main(): Promise<void> {
  for (const shell of [HOST_SHELL, GUEST_SHELL]) if (!existsSync(shell)) throw new Error(`No shell at ${shell}.`);
  const accountPort = await freePort();
  const signalPort = await freePort();
  const healthPort = await freePort();
  const turnPort = await freePort();
  const webhookSecret = secret();
  const keys = await generateAccountKeys();
  const dataDir = join(runDir, "account");
  const start = (environment: Record<string, string>) =>
    startAccountService({
      port: accountPort,
      provider: null,
      clientId: "",
      clientSecret: "",
      dataDir,
      keys,
      environment: {
        ACCOUNT_SIGN_UP: "true",
        REMOTE_SIGNAL_URL: `ws://127.0.0.1:${signalPort}/v1/signal`,
        REMOTE_AUTH_WEBHOOK_URL: `http://127.0.0.1:${signalPort}/internal/auth-events`,
        REMOTE_AUTH_WEBHOOK_SECRET: webhookSecret,
        ...environment,
      },
    });
  const first = await start({});
  const signUp = async (email: string, name: string) => {
    const answer = await api(first.origin, "/v1/auth/password/sign-up", { body: { email, password: PASSWORD, name } });
    const id = /"user":\{[^}]*"id":"([^"]+)"/u.exec(JSON.stringify(answer.body))?.[1] ?? "";
    return { id, token: textField(answer.body, "sessionToken") };
  };
  const ada = await signUp(ADA, "Ada Owner");
  const ann = await signUp(ANN, "Ann Guest");
  const bob = await signUp(BOB, "Bob Outsider");
  await first.stop();
  const service = await start(oldService ? {} : { ACCOUNT_DIRECTORY_OWNER_ID: ada.id });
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
  const origin = service.origin.replace("127.0.0.1", "localhost");
  const as = (token: string, path: string, body?: unknown) =>
    api(service.origin, path, { token, ...(body === undefined ? {} : { body }) });
  const host = await startApp("ada", origin, HOST_SHELL);
  await host.signIn(ADA);
  await host.call(
    `async () => { await window.codebot.agent.createAgent({ name: "Helper", description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local"); return true; }`,
  );
  await host.call(
    `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
  );
  await host.call(`async () => { setTimeout(() => location.reload(), 200); return true; }`);
  await sleep(5_000);
  if (settings) {
    await settingsCase(await startApp("ada-second", origin, GUEST_SHELL));
    return;
  }
  await saveChat(host, "trip", "Weekend trip");
  await saveChat(host, "work", "Work plans");
  await host.write("trip", "before the guest");
  let guest = await startApp("ann", origin, GUEST_SHELL);
  await guest.signIn(ANN);

  const guestChat = async (label: string, ms = 60_000) => {
    const found = await until(
      label,
      () => servers(guest),
      (list) => list.some((server) => server.kind !== "local" && server.state === "online"),
      ms,
    );
    return found.find((server) => server.kind !== "local" && server.state === "online")?.id ?? "";
  };
  const talk = async (label: string, channelId: string, serverId: string) => {
    const marks = [`${label} from Ada`, `${label} from Ann`];
    await host.write(channelId, marks[0] ?? "");
    await until(`${label}: Ann writes`, () => guest.write(channelId, marks[1] ?? "", serverId), Boolean);
    const both = (value: string) => marks.every((mark) => value.includes(mark));
    const atAnn = await until(`${label}: Ann reads`, () => guest.read(channelId, serverId), both);
    const atAda = await until(`${label}: Ada reads`, () => host.read(channelId), both);
    checks.add(`${label}: both read and write`, both(atAnn) && both(atAda));
    return atAnn;
  };
  const stays = async (label: string, channelId: string) => {
    await sleep(20_000);
    const listed = await host.call<ChannelGuests>(
      `async (channelId) => window.codebot.agent.channelGuests({ channelId, action: "list" }, "local")`,
      channelId,
    );
    await sleep(5_000);
    const still = (await servers(guest)).some((server) => server.kind !== "local" && server.state === "online");
    checks.add(
      `${label}: Ann is not thrown out after Accept`,
      listed.guests.length === 1 && still,
      listed.guests.length,
    );
  };
  const byLink = async (channelId: string) => {
    const made = await host.call<ChannelGuests>(
      `async (input) => window.codebot.agent.${oldHost ? "channelGuests" : "channelInvitations"}(input, "local")`,
      { channelId, action: "invite", email: ANN, showEarlier: false },
    );
    const link = new URL(made.invites[0]?.inviteUrl ?? "https://none.invalid/");
    if (!oldGuest || link.search) return link.href;
    const values = new URLSearchParams(link.hash.slice(1));
    values.set("api", `${origin.replace("127.0.0.1", "localhost")}/`);
    return `codebot://join?${values}`;
  };
  const joinByLink = async (label: string, channelId: string) => {
    const inviteUrl = await byLink(channelId);
    checks.add(`${label}: the link names no email`, !inviteUrl.includes(ANN) && inviteUrl.includes("invite="));
    const read = await guest.failure(`async (inviteUrl) => window.codebot.servers.join({ inviteUrl })`, inviteUrl);
    checks.add(`${label}: the app can read the link`, !read.includes("link"), read);
    const fields = new URLSearchParams(new URL(inviteUrl).hash.slice(1) || new URL(inviteUrl).search);
    const accepted = await as(ann.token, "/v2/remote/invites/accept", { token: fields.get("invite") });
    checks.add(`${label}: the account accepts the link`, accepted.status === 200, accepted.status);
    const serverId = await guestChat(`${label}: the chat is online`);
    const page = await talk(label, channelId, serverId);
    checks.add(`${label}: earlier messages stay hidden`, !page.includes("before the guest"));
    await stays(label, channelId);
  };

  if (opening) {
    await openingCase(
      host,
      guest,
      ann.id,
      async () => startApp("ada", origin, HOST_SHELL),
      async () => startApp("ann", origin, GUEST_SHELL),
    );
    return;
  }

  if (mode === "old-host") {
    await joinByLink("old app invites, new app joins by link", "trip");
    return;
  }

  await until(
    "the chat is in the sidebar",
    () =>
      host.call<boolean>(
        `async () => { const row = [...document.querySelectorAll(".agent-row")].find((e) => e.innerText.includes("Weekend trip")); (row?.matches("button") ? row : row?.querySelector("button") ?? row)?.click(); return Boolean(row); }`,
      ),
    Boolean,
  );
  await host.press("People", ".channel-window, .agent-window, main, body").catch(async () => {
    await host.call(`async () => document.querySelector(".group-people-button")?.click()`);
  });
  await host.press("Add people", ".group-people-dialog");
  const opened = Date.now();

  if (mode === "old-service") {
    const state = await cards(guest);
    checks.add("old service: the app shows no cards and no error", !state.supported && state.invitations.length === 0);
    await host.type(ANN, true);
    const row = await until(
      "old service: the typed email gives a link",
      () => host.text(".group-people-dialog .invite-row"),
      (value) => value.includes("Copy link"),
    );
    checks.add("old service: a typed email gives a link to copy", row.includes("Send them the link."), row);
    await host.press("Undo", ".group-people-dialog");
    await until(
      "old service: undo",
      () => host.text(".group-people-dialog .invite-row"),
      (value) => value.includes("Invite"),
    );
    await joinByLink("old service: new app joins by link", "trip");
    return;
  }

  const list = await until(
    "the list",
    () => host.text(".group-people-dialog .invite-list"),
    (value) => value.includes("Ann Guest"),
  );
  times.listMs = Date.now() - opened;
  checks.add("the list shows the people at once, without typing", list.includes("Bob Outsider"), list);
  checks.add("the mark of an email that is not confirmed is there", list.includes("Has not confirmed this email yet."));
  const clicked = Date.now();
  await host.press("Invite Ann Guest", ".group-people-dialog");
  const sent = await until(
    "the row says Invited",
    () => host.text(".group-people-dialog .invite-row"),
    (value) => value.includes("Invited") && value.includes("Undo"),
  );
  checks.add("a person from the list gets no link to send", !sent.includes("Copy link"), sent);

  if (mode === "old-guest") {
    checks.add(
      "old app: its person sees no server and no error",
      (await servers(guest)).every((server) => server.kind === "local"),
    );
    const state = JSON.stringify((await as(ada.token, "/health/ready")).status);
    checks.add("old app: the service still answers", state === "200", state);
    await host.press("Cancel the invitation for Ann Guest", ".group-people-dialog");
    await joinByLink("old app joins by link", "trip");
    return;
  }

  const card = (app: App) => app.text(".sidebar-invitation-card");
  const seen = await until(
    "the card",
    () => card(guest),
    (value) => value.includes("Weekend trip"),
    75_000,
  );
  times.cardMs = Date.now() - clicked;
  checks.add("the card names the chat and the inviter", seen.includes("Invitation from Ada"), seen);
  checks.add("the card comes in 5 seconds", times.cardMs < 5_000, times.cardMs);

  await host.press("Cancel the invitation for Ann Guest", ".group-people-dialog");
  await until(
    "the card goes",
    () => card(guest),
    (value) => value === "",
    75_000,
  );
  checks.add("undo takes the card away", true);
  checks.add(
    "the card goes without a message, as after an answer on another device",
    !(await guest.text("body")).includes("This invitation was taken back."),
  );

  await host.press("Invite Ann Guest", ".group-people-dialog");
  await until(
    "the second card",
    () => card(guest),
    (value) => value.includes("Weekend trip"),
    75_000,
  );
  await guest.press("Decline", ".sidebar-invitation-card");
  await until(
    "the decline message",
    () => guest.text("body"),
    (value) => value.includes("Invitation declined.") && value.includes("Block Ada"),
  );
  checks.add("decline shows a short message with Block", (await card(guest)) === "");
  await until(
    "Ada may ask again",
    () => host.text(".group-people-dialog .invite-row"),
    (value) => !value.includes("Undo"),
  );
  await host.press("Invite Ann Guest", ".group-people-dialog");
  const refused = await until(
    "the refusal",
    () => host.text(".group-people-dialog .invite-row"),
    (value) => value.includes("does not want this invitation."),
  );
  checks.add(
    "a new invitation after a decline is refused with the right text",
    refused.includes("Ann Guest does not want"),
    refused,
  );

  const database = new Database(join(dataDir, "account.sqlite"));
  closers.push(() => database.close());
  const later = () => {
    database.exec("PRAGMA busy_timeout = 5000");
    database
      .query("UPDATE chat_invitations SET declined_at = declined_at - ? WHERE declined_at IS NOT NULL")
      .run(2 * DAY_MS);
  };
  later();
  await host.press("Invite Ann Guest", ".group-people-dialog");
  await until(
    "the card after a day",
    () => card(guest),
    (value) => value.includes("Weekend trip"),
    75_000,
  );
  const pressed = Date.now();
  await guest.press("Accept", ".sidebar-invitation-card");
  const door = await guestChat("Accept opens the connection");
  await talk("after Accept", "trip", door);
  times.acceptToMessageMs = Date.now() - pressed;
  const shown = await until(
    "the chat is on the screen",
    () => guest.text("body"),
    (value) => value.includes("after Accept from Ada"),
  );
  checks.add("Accept opens the chat on the screen", shown.includes("after Accept from Ada"));
  checks.add("earlier messages stay hidden", !(await guest.read("trip", door)).includes("before the guest"));
  await stays("card", "trip");
  checks.add(
    "the person is gone from the list of people to invite",
    !(await host.text(".group-people-dialog .invite-list")).includes("Ann Guest"),
  );

  const memberOf = async (channelId: string) =>
    (
      await host.call<ChannelGuests>(
        `async (channelId) => window.codebot.agent.channelGuests({ channelId, action: "list" }, "local")`,
        channelId,
      )
    ).guests[0]?.memberId ?? "";
  await host.call(
    `async (memberId) => window.codebot.agent.channelGuests({ channelId: "trip", action: "remove", memberId }, "local")`,
    await memberOf("trip"),
  );
  await until(
    "the removed person has no chat",
    () => servers(guest),
    (value) => value.every((server) => server.kind === "local"),
    75_000,
  );
  checks.add("a removed person loses the chat", true);
  await until(
    "Ann is in the list again",
    () => host.text(".group-people-dialog .invite-list"),
    (value) => value.includes("Ann Guest"),
    30_000,
  );
  await host.press("Invite Ann Guest", ".group-people-dialog");
  await until(
    "the card after the removal",
    () => card(guest),
    (value) => value.includes("Weekend trip"),
    75_000,
  );
  await guest.press("Accept", ".sidebar-invitation-card");
  const back = await guestChat("the person is back");
  await talk("after remove and invite again", "trip", back);
  await stays("after remove and invite again", "trip");

  const typedBefore = JSON.stringify((await as(ann.token, "/v2/chat-invitations")).body);
  const invitations = (input: ChannelInvitationsInput) =>
    host.call<ChannelInvitations>(`async (input) => window.codebot.agent.channelInvitations(input, "local")`, input);
  await host.type(BOB, true);
  const bobRow = await until(
    "the typed email",
    () => host.text(".group-people-dialog .invite-row"),
    (value) => value.includes("Copy link"),
  );
  checks.add(
    "Enter on a typed email of an account that is not confirmed gives only a link",
    bobRow.includes("Undo"),
    bobRow,
  );
  checks.add(
    "that account gets no card",
    !JSON.stringify((await as(bob.token, "/v2/chat-invitations")).body).includes("inviteId"),
  );
  const known = await invitations({ channelId: "work", action: "invite", email: ANN, showEarlier: false });
  checks.add(
    "a typed email of a known person that is not confirmed gives only a link",
    known.invites[0]?.delivery === "link" &&
      JSON.stringify((await as(ann.token, "/v2/chat-invitations")).body) === typedBefore,
  );
  const stranger = await as(bob.token, "/v2/people");
  checks.add(
    "a stranger sees no account",
    ['{"scope":"known","truncated":false,"people":[]}', '{"scope":"none","truncated":false,"people":[]}'].includes(
      JSON.stringify(stranger.body),
    ),
    stranger.body,
  );
  const guestSees = JSON.stringify((await as(ann.token, "/v2/people")).body);
  checks.add(
    "a guest who is not allowed on this CodeBot sees no account outside the chat",
    !guestSees.includes(BOB),
    guestSees,
  );

  await invitations({ channelId: "work", action: "invite", userId: ann.id, showEarlier: false });
  await until(
    "the card of Work",
    () => card(guest),
    (value) => value.includes("Work plans"),
    75_000,
  );
  await host.call(
    `async () => window.codebot.agent.channelCommand({ type: "archive", operationId: crypto.randomUUID(), channelId: "work", archived: true }, "local")`,
  );
  await until(
    "the card of the archived chat goes",
    () => card(guest),
    (value) => value === "",
    75_000,
  );
  checks.add("an archived chat takes its card away", true);

  await saveChat(host, "games", "Games night");
  await invitations({ channelId: "games", action: "invite", userId: ann.id, showEarlier: false });
  await until(
    "the card of Games",
    () => card(guest),
    (value) => value.includes("Games night"),
    75_000,
  );
  await guest.quit();
  await saveChat(host, "dinner", "Dinner");
  await invitations({ channelId: "dinner", action: "invite", userId: ann.id, showEarlier: false });
  guest = await startApp("ann", origin, GUEST_SHELL);
  const signedIn = await guest.call<{ status: string }>(`async () => window.codebot.auth.getState()`);
  if (signedIn.status !== "signed_in") await guest.signIn(ANN);
  const both = await until(
    "both cards after a start",
    () => card(guest),
    (value) => value.includes("Dinner") && value.includes("Games night"),
    75_000,
  );
  checks.add(
    "a closed app shows the cards at its next start, newest first",
    both.indexOf("Dinner") < both.indexOf("Games night"),
    both,
  );

  const insert = database.prepare(
    `INSERT INTO chat_invitations(invite_id, host_id, chat_key, chat_name, from_user_id, to_user_id, to_email, by_email, created_at, expires_at, cancelled_at)
     VALUES (?, 'none', 'other', 'Other', ?, NULL, 'x@example.com', 1, ?, ?, ?)`,
  );
  const now = Date.now();
  for (let index = 0; index < 30; index += 1) insert.run(crypto.randomUUID(), ada.id, now, now + DAY_MS, now);
  await host.type("", false);
  await host
    .press("Cancel the invitation for bob@example.com", ".group-people-dialog")
    .catch(() => host.press("Cancel the invitation for Bob Outsider", ".group-people-dialog"));
  await host.press("Invite Bob Outsider", ".group-people-dialog");
  const limited = await until(
    "the limit",
    () => host.text(".group-people-dialog .invite-row"),
    (value) => value.includes("You sent many invitations today."),
  );
  checks.add("the daily limit shows the right text", limited.includes("Try again tomorrow."), limited);

  await guestChat("the chat is online after the start");
  await host.quit();
  const offline = await until(
    "Ada is offline",
    () => servers(guest),
    (value) => value.some((server) => server.kind !== "local" && server.state !== "online"),
    90_000,
  );
  checks.add(
    "the chat stays in the list while the Mac of Ada is off",
    offline.length >= 2,
    offline.map((server) => server.state),
  );
  await guest.press("Accept", ".sidebar-invitation-card");
  await until(
    "Accept without the other Mac",
    () => servers(guest),
    (value) => value.length >= 3,
    60_000,
  );
  checks.add(
    "Accept works while the Mac of Ada is off",
    !(await guest.text(".sidebar-invitation-card")).includes("could not"),
  );
  await guest.call(`async () => window.codebot.auth.logout()`);
  await until(
    "no card without an account",
    () => card(guest),
    (value) => value === "",
    30_000,
  );
  checks.add("sign-out clears the cards at once", true);
  const channels = await guest.call<ChannelSummary[]>(`async () => window.codebot.agent.listChannels("local")`);
  checks.add("the own chats of Ann are unchanged", channels.length === 0, channels.length);
}

let code = 1;
try {
  await main();
  checks.add("times", true, times);
  code = (await checks.writeReport(
    `chat-invitation-two-apps-${opening ? "opening-" : settings ? "settings-" : ""}${mode}`,
  ))
    ? 0
    : 1;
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
say(`times ${JSON.stringify(times)}`);
say(`RESULT ${mode}: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);
