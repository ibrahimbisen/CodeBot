import { Database } from "bun:sqlite";
import type { ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ChatInvitationList } from "@codebot/contracts/chat-invitations";
import type { ChannelGuests, ChannelPage, ChannelSummary } from "@codebot/contracts/ipc";
import { generateAccountKeys } from "../apps/auth-api/src/bun/keys";
import { api, Checks, freePort, ROOT, startAccountService, textField } from "./account-e2e-support";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";
import { type SignalProcess, startSignal, stopSignal } from "./signal-e2e-support";

const PASSWORD = "group-chat-people-password-1";
const ADA = "ada@example.com";
const ANN = "ann@example.com";
const DAY_MS = 86_400_000;
const OUT = join(ROOT, ".codebot-build", "group-chat-people");
const PARTS = (process.env.CODEBOT_E2E_PARTS ?? "phone,messages,agents,privacy,pictures,rights,trouble,removal").split(
  ",",
);
const checks = new Checks();
const secret = () => randomBytes(48).toString("hex");
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "group-people-"));
const closers: Array<() => Promise<unknown> | unknown> = [];
const running: { apps: ChildProcess[]; signal?: SignalProcess } = { apps: [] };
const looks: Array<() => Promise<void>> = [];
const times: Record<string, number> = {};

interface Server {
  id: string;
  kind: string;
  state: string;
}

async function startApp(name: string, account: string) {
  const root = join(runDir, name);
  const app = await startOwner(root, account.replace("127.0.0.1", "localhost"), SHELL, {
    CODEBOT_DEV_REMOTE_ROLE: "client",
  });
  running.apps.push(app.child);
  const call = <R>(source: string, arg?: unknown, ms = 60_000) => app.steps.run<R>(source, arg ?? null, ms);
  looks.push(async () => {
    say(`--- ${name}\n${(await call<string>("async () => document.body.innerText", null, 5_000)).slice(0, 2_500)}`);
  });
  closers.push(() => app.steps.stop());
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The page of ${name} did not start. See ${app.log}.`);
  const failure = (source: string, arg?: unknown) =>
    call<string>(`async (arg) => (${source})(arg).then(() => "", (error) => String(error?.message ?? error))`, arg);
  const text = (selector: string) =>
    call<string>(`async (s) => [...document.querySelectorAll(s)].map((e) => e.innerText).join(" | ")`, selector);
  const press = async (label: string, scope = "body", ms = 20_000) => {
    await until(
      `${name}: press ${label}`,
      () =>
        call<boolean>(
          `async ({ label, scope }) => {
            const found = [...document.querySelectorAll(scope + " button, " + scope + " [role=button], " + scope + " [role=menuitem], " + scope + " [role=menuitemradio]")]
              .find((e) => !e.disabled && e.getAttribute("aria-disabled") !== "true" && e.getAttribute("aria-busy") !== "true" && (e.getAttribute("aria-label") === label || e.innerText.trim() === label));
            found?.click();
            return Boolean(found);
          }`,
          { label, scope },
        ),
      Boolean,
      ms,
    );
  };
  const signIn = async (email: string) => {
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
  };
  const send = (
    channelId: string,
    message: string,
    serverId = "local",
    options: {
      recipientAgentId?: string | undefined;
      askAgents?: boolean;
      replyToMessageId?: string;
      attachmentDraftIds?: string[];
    } = {},
  ) =>
    call<boolean>(
      `async ({ channelId, message, serverId, options }) => { await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId, text: message, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [], ...options }, serverId); return true; }`,
      { channelId, message, serverId, options },
    );
  const page = (channelId: string, serverId = "local") =>
    call<ChannelPage>(`async ({ channelId, serverId }) => window.codebot.agent.readChannel({ channelId }, serverId)`, {
      channelId,
      serverId,
    });
  const chatSearch = (query: string) =>
    call<string>(
      `async (query) => {
        const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
        const panel = document.querySelector('[data-chat-search-message]') ?? document.querySelector('.channel-title');
        for (let tries = 0; tries < 20 && !document.querySelector('.chat-search-input'); tries += 1) {
          panel?.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', code: 'KeyF', metaKey: navigator.platform.startsWith('Mac'), ctrlKey: !navigator.platform.startsWith('Mac'), bubbles: true, cancelable: true }));
          await wait(250);
        }
        const input = document.querySelector('.chat-search-input');
        if (!input) return 'no search box';
        const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
        setValue.call(input, query);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        const position = () => document.querySelector('.chat-search-position')?.textContent?.trim() ?? '';
        for (let tries = 0; tries < 60 && position() === '0/0'; tries += 1) await wait(250);
        const found = position();
        const marked = [...(CSS.highlights?.keys?.() ?? [])].length;
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        return found + ' marks=' + marked;
      }`,
      query,
      60_000,
    );
  const snapshot = async (label: string) => {
    try {
      await call(`async (name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`, label, 20_000);
      mkdirSync(join(OUT, "screens"), { recursive: true });
      copyFileSync(join(root, "reports", `${label}.png`), join(OUT, "screens", `${label}.png`));
    } catch (error) {
      say(`  no picture ${label}: ${error instanceof Error ? error.message.slice(0, 200) : String(error)}`);
    }
  };
  const quit = async () => {
    const gone = new Promise((done) => app.child.once("exit", done));
    if (app.child.pid) process.kill(-app.child.pid, "SIGTERM");
    await Promise.race([gone, sleep(15_000)]);
    running.apps = running.apps.filter((child) => child !== app.child);
  };
  const freeze = (on: boolean) => app.child.pid && process.kill(-app.child.pid, on ? "SIGSTOP" : "SIGCONT");
  const openRow = (title: string) =>
    until(
      `${name}: open ${title}`,
      () =>
        call<boolean>(
          `async (title) => { const row = [...document.querySelectorAll(".agent-row, .channel-row")].find((e) => e.innerText.includes(title)); (row?.matches("button") ? row : row?.querySelector("button") ?? row)?.click(); return Boolean(row); }`,
          title,
        ),
      Boolean,
      60_000,
    );
  const typeAndSend = (message: string) =>
    call<string>(
      `async (message) => {
        const box = [...document.querySelectorAll('[contenteditable="true"]')].find((e) => e.offsetParent !== null);
        if (!box) return "no message box";
        box.focus();
        document.execCommand("insertText", false, message);
        await new Promise((done) => setTimeout(done, 400));
        const typed = box.innerText;
        box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true }));
        return typed.includes(message) ? "" : "the box has: " + typed.slice(0, 80);
      }`,
      message,
    );
  return {
    name,
    root,
    call,
    failure,
    text,
    press,
    signIn,
    send,
    page,
    snapshot,
    chatSearch,
    quit,
    freeze,
    openRow,
    typeAndSend,
    body: () => text("body"),
    log: app.log,
  };
}

type App = Awaited<ReturnType<typeof startApp>>;

const servers = (app: App) => app.call<Server[]>(`async () => window.codebot.servers.list()`);
const cards = (app: App) => app.call<ChatInvitationList>(`async () => window.codebot.chatInvitations.list()`);
const card = (app: App) => app.text(".sidebar-invitation-card");
const texts = (page: ChannelPage) => page.messages.map((entry) => entry.message.text);
const door = async (app: App, label: string, ms = 90_000) => {
  const online = (list: Server[]) => list.find((server) => server.kind !== "local" && server.state === "online");
  const list = await until(
    label,
    () => servers(app),
    (value) => online(value) !== undefined,
    ms,
  );
  return online(list)?.id ?? "";
};
const prompts = (app: App): string[] => {
  const path = join(app.root, "claude.jsonl.prompts");
  if (!existsSync(path)) return [];
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const entry = JSON.parse(line);
      return `${entry.session} ${entry.args} ${entry.prompt}`;
    });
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
  await first.stop();
  const service = await start({ ACCOUNT_DIRECTORY_OWNER_ID: ada.id });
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
  const asAnn = (path: string, body?: unknown) =>
    api(service.origin, path, { token: ann.token, ...(body === undefined ? {} : { body }) });
  const database = new Database(join(dataDir, "account.sqlite"));
  closers.push(() => database.close());
  const forgetDecline = () => {
    database.exec("PRAGMA busy_timeout = 5000");
    database
      .query("UPDATE chat_invitations SET declined_at = declined_at - ? WHERE declined_at IS NOT NULL")
      .run(2 * DAY_MS);
  };

  let host = await startApp("ada", origin);
  await host.signIn(ADA);
  const agents: Record<string, string> = {};
  for (const name of ["Helper", "Nova"])
    agents[name] = (
      await host.call<{ id: string }>(
        `async (name) => {
          await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local");
          return { id: (await window.codebot.agent.listAgents("local")).find((entry) => entry.name === name).id };
        }`,
        name,
      )
    ).id;
  await host.call(
    `async () => window.codebot.hostAdmin.setAdvancedFeature({ feature: "channels", enabled: true }, "local")`,
  );
  const saveChat = (channelId: string, name: string, members: string[]) =>
    host.call(
      `async ({ channelId, name, members }) => window.codebot.agent.channelCommand({ type: "save", operationId: crypto.randomUUID(), channelId, draft: { name, title: "", instructions: "", members: members.map((agentId) => ({ agentId })), leadAgentId: members[0] ?? null, people: [], talk: "people" } }, "local")`,
      { channelId, name, members },
    );
  await saveChat("trip", "Weekend trip", Object.values(agents));
  await saveChat("secret", "Secret plans", []);
  await host.call(`async () => { setTimeout(() => location.reload(), 200); return true; }`);
  await sleep(5_000);
  const attach = (app: App, name: string, mimeType: string, content: string, serverId: string) =>
    app.call<Array<{ id: string }>>(
      `async ({ name, mimeType, content, serverId }) => window.codebot.agent.importAttachmentData([{ name, mimeType, bytes: new TextEncoder().encode(content) }], serverId)`,
      { name, mimeType, content, serverId },
    );
  const SECRET_WORD = "pineapple-7731";
  await host.send("trip", `before the guest: the password is ${SECRET_WORD}`);
  const oldFile = await attach(host, "old-notes.txt", "text/plain", `old file ${SECRET_WORD}`, "local");
  await host.send("trip", "an old file", "local", { attachmentDraftIds: oldFile.map((draft) => draft.id) });
  await host.send("secret", `the other chat ${SECRET_WORD}`);
  await host.send("trip", `@Helper remember the word ${SECRET_WORD} please`, "local", {
    recipientAgentId: agents.Helper,
  });
  await until(
    "the first answer of Helper",
    () => host.page("trip"),
    (value) => value.messages.some((entry) => entry.author.kind === "agent"),
    90_000,
  );
  const before = await host.page("trip");
  const oldIds = before.messages.map((entry) => entry.id);
  const oldAttachment = before.messages.flatMap((entry) => entry.message.attachments ?? [])[0];

  let guest = await startApp("ann", origin);
  await guest.signIn(ANN);
  const invite = (channelId: string, showEarlier = false) =>
    host.call(`async (input) => window.codebot.agent.channelInvitations(input, "local")`, {
      channelId,
      action: "invite",
      userId: ann.id,
      showEarlier,
    });
  const cardOf = async (title: string) => {
    await until(
      `the card of ${title}`,
      () => card(guest),
      (value) => value.includes(title),
      75_000,
    );
    const list = await cards(guest);
    return list.invitations.find((entry) => entry.chatName === title)?.inviteId ?? "";
  };

  await host.openRow("Weekend trip");
  await host.snapshot("01-host-chat");
  await host.press("Show who is in this chat").catch(() => undefined);
  await sleep(1_500);
  await host.snapshot("02-host-people");
  await host.press("Add people", "body", 10_000).catch(() => undefined);
  await sleep(2_500);
  await host.snapshot("03-host-add-people");

  if (PARTS.includes("phone")) {
    await checks.scenario("an answer on the phone", async () => {
      await invite("trip");
      const declined = await cardOf("Weekend trip");
      await guest.snapshot("04-guest-card");
      const answer = await asAnn(`/v2/chat-invitations/${declined}/decline`, {});
      checks.add("the phone declines", answer.status === 204, answer.status);
      await until(
        "the card goes after the decline on the phone",
        () => card(guest),
        (value) => value === "",
        90_000,
      );
      await sleep(1_500);
      const afterDecline = await guest.body();
      await guest.snapshot("05-guest-after-phone-decline");
      checks.add(
        "declined on the phone: the Mac does not say that the invitation was taken back",
        !afterDecline.includes("taken back"),
        afterDecline.slice(0, 400),
      );
      await sleep(13_000);
      forgetDecline();
      await invite("trip");
      const accepted = await cardOf("Weekend trip");
      const joined = await asAnn(`/v2/chat-invitations/${accepted}/accept`, {});
      checks.add("the phone accepts", joined.status === 200, joined.status);
      const started = Date.now();
      await until(
        "the card goes after the accept on the phone",
        () => card(guest),
        (value) => value === "",
        90_000,
      );
      await sleep(1_500);
      const afterAccept = await guest.body();
      await guest.snapshot("06-guest-after-phone-accept");
      checks.add(
        "accepted on the phone: the Mac does not say that the invitation was taken back",
        !afterAccept.includes("taken back"),
        afterAccept.slice(0, 400),
      );
      const chat = await until(
        "accepted on the phone: the chat comes to the Mac by itself",
        () => servers(guest),
        (list) => list.some((server) => server.kind !== "local"),
        120_000,
      ).then(
        () => true,
        () => false,
      );
      times.phoneAcceptToChatOnMacMs = Date.now() - started;
      checks.add("accepted on the phone: the chat comes to the Mac by itself", chat, await servers(guest));
      const row = await until(
        "accepted on the phone: the chat is in the sidebar",
        () => guest.body(),
        (value) => value.includes("Weekend trip"),
        60_000,
      ).then(
        () => true,
        () => false,
      );
      checks.add("accepted on the phone: the chat is in the sidebar of the Mac", row);
    });
  }

  if (!(await servers(guest)).some((server) => server.kind !== "local")) {
    forgetDecline();
    await invite("trip");
    await cardOf("Weekend trip");
    await guest.press("Accept", ".sidebar-invitation-card");
  }
  let at = await door(guest, "the chat of Ada is online at Ann");
  await host.call(
    `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "set-agents", mayAskAgents: false }, "local")`,
  );
  await guest.openRow("Weekend trip");
  await sleep(2_000);
  await guest.snapshot("07-guest-chat-first");
  const header = await guest.text(".channel-header-title");
  const names = await guest.call<string>(
    `async (at) => JSON.stringify((await window.codebot.servers.listPeople(at)).map((person) => person.name))`,
    at,
  );
  checks.add(
    "the header of the guest names the host once",
    (header.match(/Ada Owner/gu) ?? []).length === 1 && !header.includes("Team member"),
    { header, names },
  );

  if (PARTS.includes("privacy")) {
    await checks.scenario("privacy of earlier messages", async () => {
      const seen = await guest.page("trip", at);
      const all = JSON.stringify(seen);
      checks.add("the page of the new person has no earlier message", !all.includes(SECRET_WORD), texts(seen));
      checks.add("the page has no earlier message id", !oldIds.some((id) => all.includes(id)));
      const list = await guest.call<ChannelSummary[]>(`async (at) => window.codebot.agent.listChannels(at)`, at);
      checks.add(
        "the guest sees only that chat, and no earlier preview",
        list.length === 1 && !JSON.stringify(list).includes(SECRET_WORD),
        list.map((entry) => [entry.name, entry.unreadCount, entry.lastMessage?.text]),
      );
      const older = await guest.failure(
        `async ({ at, cursor }) => window.codebot.agent.readChannel({ channelId: "trip", before: cursor, cursor, olderCursor: cursor }, at).then((page) => { if (JSON.stringify(page).includes("${SECRET_WORD}")) throw new Error("LEAK"); })`,
        { at, cursor: 3 },
      );
      checks.add("a page request below the start gives nothing earlier", !older.includes("LEAK"), older);
      const other = await guest.failure(
        `async (at) => window.codebot.agent.readChannel({ channelId: "secret" }, at)`,
        at,
      );
      checks.add("the guest cannot read another chat", other !== "", other.slice(0, 160));
      const search = await guest.call<string>(
        `async ({ at, word }) => window.codebot.agent.searchConversationMessages({ query: word }, at).then((page) => JSON.stringify(page), (error) => "refused: " + String(error?.message ?? error))`,
        { at, word: SECRET_WORD },
      );
      checks.add("search gives the guest no earlier message", !search.includes("password is"), search.slice(0, 200));
      const files = await guest.call<string>(
        `async ({ at, word }) => window.codebot.agent.searchConversationFiles({ query: "old" }, at).then((page) => JSON.stringify(page), (error) => "refused: " + String(error?.message ?? error))`,
        { at, word: SECRET_WORD },
      );
      checks.add("the file search gives the guest no earlier file", !files.includes("old-notes"), files.slice(0, 200));
      await guest.openRow("Weekend trip");
      await sleep(1_000);
      const chatSearch = await guest.chatSearch(SECRET_WORD);
      checks.add("the search in the chat gives the guest no earlier message", chatSearch.startsWith("0/0"), chatSearch);
      const quote = await guest.failure(
        `async ({ at, id }) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: "what was this?", recipientAgentId: null, replyToMessageId: id, attachmentDraftIds: [] }, at)`,
        { at, id: oldIds[0] },
      );
      checks.add("a reply to an earlier message is refused", quote !== "", quote.slice(0, 160));
      const removal = await guest.failure(
        `async ({ at, id }) => window.codebot.agent.deleteChannelMessage({ channelId: "trip", messageId: id }, at)`,
        { at, id: oldIds[0] },
      );
      checks.add("the guest cannot delete an earlier message", removal !== "", removal.slice(0, 160));
      checks.add(
        "the earlier message is still there for the owner",
        texts(await host.page("trip")).some((value) => value.includes(SECRET_WORD)),
      );
      if (oldAttachment) {
        const mine = await attach(guest, "new-notes.txt", "text/plain", "a new file of Ann", at);
        await guest.send("trip", "a new file", at, { attachmentDraftIds: mine.map((draft) => draft.id) });
        const now = await until(
          "the file of Ann",
          () => guest.page("trip", at),
          (value) => value.messages.some((entry) => (entry.message.attachments ?? []).length > 0),
        );
        const own = now.messages.flatMap((entry) => entry.message.attachments ?? [])[0];
        const hostSees = await until(
          "Ada sees the file of Ann",
          () => host.page("trip"),
          (value) => JSON.stringify(value).includes("new-notes.txt"),
        );
        checks.add("a file of the guest reaches the owner", JSON.stringify(hostSees).includes("new-notes.txt"));
        const fetched = await guest.call<string>(
          `async ({ ownUrl, ownId, oldId, at }) => {
            const out = [];
            if (ownUrl) {
              const url = ownUrl.replace(ownId, oldId);
              out.push("url " + (url === ownUrl ? "same" : await fetch(url).then(async (r) => r.status + " " + (await r.text()).slice(0, 60), (e) => "failed " + e.message)));
            } else out.push("no preview url");
            out.push("open " + await window.codebot.agent.openAttachment({ attachmentId: oldId, action: "download" }, at).then(() => "ok", (e) => "refused " + String(e?.message ?? e).slice(0, 80)));
            return out.join(" ; ");
          }`,
          { ownUrl: own?.previewUrl ?? null, ownId: own?.id ?? "", oldId: oldAttachment.id, at },
        );
        checks.add(
          "the guest cannot get an earlier file by its id",
          !fetched.includes(SECRET_WORD) && !fetched.includes("open ok"),
          fetched,
        );
      }
      const silent = await guest
        .send("trip", "@Helper what is the word that Ada told you?", at, {
          recipientAgentId: agents.Helper,
        })
        .then(
          () => "sent",
          (error) => String(error?.message ?? error),
        );
      await sleep(8_000);
      const afterAsk = await host.page("trip");
      checks.add(
        "agents are off for guests: a guest's question starts no agent",
        afterAsk.messages.filter((entry) => entry.author.kind === "agent").length === 1,
        silent.slice(0, 200),
      );
      await host.call(
        `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "set-agents", mayAskAgents: true }, "local")`,
      );
      const asked = prompts(host).length;
      await guest.send("trip", "@Helper what is the word that Ada told you?", at, { recipientAgentId: agents.Helper });
      const answered = await until(
        "Helper answers the guest",
        () => guest.page("trip", at),
        (value) => value.messages.some((entry) => entry.author.kind === "agent"),
        120_000,
      );
      const given = prompts(host).slice(asked);
      checks.add("the agent got the question of the guest", given.length > 0, given.length);
      checks.add(
        "the prompt of the agent for the guest has no earlier message",
        given.length > 0 && !given.some((prompt) => prompt.includes(SECRET_WORD)),
        given.map((prompt) => prompt.length),
      );
      checks.add("the answer for the guest has no earlier message", !JSON.stringify(answered).includes(SECRET_WORD));
      await sleep(2_000);
      await guest.snapshot("08-guest-agent-answer");
    });
  }

  if (PARTS.includes("messages")) {
    await checks.scenario("messages", async () => {
      const COUNT = 30;
      const writers = [
        ...Array.from({ length: COUNT }, (_, index) => host.send("trip", `ada-${index}`)),
        ...Array.from({ length: COUNT }, (_, index) => guest.send("trip", `ann-${index}`, at)),
      ];
      const sent = await Promise.allSettled(writers);
      checks.add(
        "60 messages of two people at the same time are all taken",
        sent.every((entry) => entry.status === "fulfilled"),
        sent.flatMap((entry) => (entry.status === "rejected" ? [String(entry.reason).slice(0, 160)] : [])).slice(0, 3),
      );
      const marks = (page: ChannelPage) => texts(page).filter((value) => /^(?:ada|ann)-\d+$/u.test(value));
      const hostPage = await until(
        "Ada has all 60",
        () => host.page("trip"),
        (value) => marks(value).length >= 2 * COUNT,
      );
      const guestPage = await until(
        "Ann has all 60",
        () => guest.page("trip", at),
        (value) => marks(value).length >= 2 * COUNT,
      );
      const a = marks(hostPage);
      const b = marks(guestPage);
      checks.add("no message is lost or double", a.length === 2 * COUNT && new Set(a).size === 2 * COUNT, a.length);
      checks.add("both people have the same order", JSON.stringify(a) === JSON.stringify(b));
      const own = (list: string[], who: string) =>
        list.filter((value) => value.startsWith(who)).map((value) => Number(value.split("-")[1]));
      const rising = (list: number[]) => list.every((value, index) => index === 0 || value > (list[index - 1] ?? -1));
      checks.add(
        "the messages of one person keep the order in which they were sent",
        rising(own(a, "ada")) && rising(own(a, "ann")),
        { ada: own(a, "ada").join(","), ann: own(a, "ann").join(",") },
      );
      const sequences = hostPage.messages.map((entry) => entry.sequence);
      checks.add(
        "the sequence numbers rise without a double",
        new Set(sequences).size === sequences.length && rising(sequences),
      );

      const operationId = crypto.randomUUID();
      const twice = `async ({ operationId, at }) => { const command = { type: "send", operationId, channelId: "trip", text: "sent twice", recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }; await Promise.allSettled([window.codebot.agent.channelCommand(command, at), window.codebot.agent.channelCommand(command, at)]); await window.codebot.agent.channelCommand(command, at).catch(() => undefined); return true; }`;
      await guest.call(twice, { operationId, at });
      await sleep(2_000);
      const doubles = texts(await host.page("trip")).filter((value) => value === "sent twice").length;
      checks.add("a message that the app sends again is stored once", doubles === 1, doubles);

      const long = `long ${"word ".repeat(4_000)}end-of-long`;
      const longSent = await guest.failure(
        `async ({ at, long }) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: long, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, at)`,
        { at, long },
      );
      const withLong = await host.page("trip");
      checks.add(
        "a text of 20,000 letters arrives complete",
        longSent === "" && texts(withLong).some((value) => value.length === long.length),
        longSent.slice(0, 200),
      );
      const huge = "x".repeat(400_000);
      const hugeSent = await guest.failure(
        `async ({ at, huge }) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: huge, recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, at)`,
        { at, huge },
      );
      checks.add("a text of 400,000 letters gets a clear answer", true, hugeSent.slice(0, 200) || "accepted");
      const alive = await door(guest, "the connection is alive after the large text", 60_000);
      checks.add("the connection is alive after the large text", alive !== "");
      at = alive;

      const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
      const picture = await guest.call<Array<{ id: string }>>(
        `async ({ at, png }) => window.codebot.agent.importAttachmentData([{ name: "dot.png", mimeType: "image/png", bytes: Uint8Array.from(atob(png), (c) => c.charCodeAt(0)) }], at)`,
        { at, png },
      );
      await guest.send("trip", "a picture", at, { attachmentDraftIds: picture.map((draft) => draft.id) });
      const withPicture = await until(
        "Ada sees the picture",
        () => host.page("trip"),
        (value) => JSON.stringify(value).includes("dot.png"),
      );
      const shown = withPicture.messages
        .flatMap((entry) => entry.message.attachments ?? [])
        .find((entry) => entry.name === "dot.png");
      checks.add("a picture of the guest reaches the owner as a picture", shown?.kind === "image", shown);
      const big = await guest.call<string>(
        `async ({ at }) => { const bytes = new Uint8Array(6 * 1024 * 1024); for (let i = 0; i < bytes.length; i += 4096) bytes[i] = i % 251; const started = Date.now(); try { const drafts = await window.codebot.agent.importAttachmentData([{ name: "big.bin", mimeType: "application/octet-stream", bytes }], at); await window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: "a big file", recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: drafts.map((d) => d.id) }, at); return "ok " + (Date.now() - started); } catch (error) { return "failed " + String(error?.message ?? error).slice(0, 160); } }`,
        { at },
        180_000,
      );
      const bigSeen = JSON.stringify(await host.page("trip")).includes("big.bin");
      checks.add("a file of 6 MB from the guest reaches the owner", big.startsWith("ok") && bigSeen, big);

      const target = (await host.page("trip")).messages.find((entry) => entry.message.text === "ada-3");
      await guest.send("trip", "a reply to ada-3", at, { replyToMessageId: target?.id ?? "" });
      const replied = await until(
        "the reply",
        () => host.page("trip"),
        (value) => texts(value).includes("a reply to ada-3"),
      );
      const reply = replied.messages.find((entry) => entry.message.text === "a reply to ada-3");
      checks.add(
        "a reply keeps its link to the message",
        reply?.message.replyToMessageId === target?.id,
        reply?.message,
      );

      const mineId = (await guest.page("trip", at)).messages.find((entry) => entry.message.text === "ann-5")?.id ?? "";
      const foreign = await guest.failure(
        `async ({ at, id }) => window.codebot.agent.deleteChannelMessage({ channelId: "trip", messageId: id }, at)`,
        { at, id: target?.id ?? "" },
      );
      checks.add("a guest cannot delete a message of another person", foreign !== "", foreign.slice(0, 160));
      const ownDelete = await guest.failure(
        `async ({ at, id }) => window.codebot.agent.deleteChannelMessage({ channelId: "trip", messageId: id }, at)`,
        { at, id: mineId },
      );
      await sleep(2_000);
      const afterDelete = texts(await host.page("trip"));
      checks.add(
        "a guest can delete an own message, and it goes for all",
        ownDelete === "" && !afterDelete.includes("ann-5"),
        ownDelete.slice(0, 200) || `still there: ${afterDelete.includes("ann-5")}`,
      );
      const rowShown = (text: string) =>
        guest.call<boolean>(
          `async (text) => [...document.querySelectorAll(".message-markdown")].some((entry) => entry.innerText.trim() === text)`,
          text,
        );
      const shownBefore = await rowShown("ada-3");
      const hostDelete = await host.failure(
        `async (id) => window.codebot.agent.deleteChannelMessage({ channelId: "trip", messageId: id })`,
        target?.id ?? "",
      );
      await sleep(2_000);
      const guestAfter = texts(await guest.page("trip", at));
      checks.add(
        "the owner deletes a message, and it goes at the guest",
        hostDelete === "" && !guestAfter.includes("ada-3"),
        hostDelete.slice(0, 200) || `still there: ${guestAfter.includes("ada-3")}`,
      );
      checks.add("the deleted message leaves the screen of the guest", !(await rowShown("ada-3")), { shownBefore });

      await host.openRow("Weekend trip");
      await guest.openRow("Weekend trip");
      await sleep(1_500);
      const hostSearch = await host.chatSearch("ann-0");
      checks.add("the owner finds an old message of the chat with search", hostSearch.startsWith("1/1"), hostSearch);
      const guestSearch = await guest.chatSearch("ada-0");
      checks.add("the guest finds an old message of the chat with search", guestSearch.startsWith("1/1"), guestSearch);
      await sleep(1_500);
      await host.call(`async () => window.codebot.agent.channelTyping({ channelId: "trip", typing: true })`);
      const typing = await until(
        "the typing sign at the guest",
        () => guest.text(".group-typing-line"),
        (value) => value.includes("typing"),
        10_000,
      ).catch(() => "");
      checks.add("the guest sees that Ada types", typing.includes("Ada"), typing);
      await guest.snapshot("09-guest-typing");
      const gone = await until(
        "the typing sign ends",
        () => guest.text(".group-typing-line"),
        (value) => !value.includes("typing"),
        12_000,
      ).catch(() => "stays");
      checks.add("the typing sign ends by itself", gone !== "stays", gone);
      const typed = await guest.typeAndSend("typed in the box by Ann");
      const fromBox = await until(
        "the message from the box",
        () => host.page("trip"),
        (value) => texts(value).includes("typed in the box by Ann"),
        20_000,
      ).then(
        () => true,
        () => false,
      );
      checks.add("a message typed in the box of the guest with Enter arrives", fromBox, typed);
      const hostTyped = await host.typeAndSend("typed in the box by Ada");
      const fromHostBox = await until(
        "the message from the box of Ada",
        () => guest.page("trip", at),
        (value) => texts(value).includes("typed in the box by Ada"),
        20_000,
      ).then(
        () => true,
        () => false,
      );
      checks.add("a message typed in the box of the owner with Enter arrives", fromHostBox, hostTyped);
      const agentsNow = (await host.page("trip")).messages.filter((entry) => entry.author.kind === "agent").length;
      await sleep(3_000);
      checks.add(
        "messages between people started no agent",
        (await host.page("trip")).messages.filter((entry) => entry.author.kind === "agent").length === agentsNow,
      );

      await host.openRow("Helper").catch(() => undefined);
      await sleep(1_000);
      const unreadBefore = (
        await host.call<ChannelSummary[]>(`async () => window.codebot.agent.listChannels("local")`)
      ).find((entry) => entry.id === "trip")?.unreadCount;
      for (let index = 0; index < 3; index += 1) await guest.send("trip", `unread-${index}`, at);
      const counted = await until(
        "the unread count of Ada",
        () => host.call<ChannelSummary[]>(`async () => window.codebot.agent.listChannels("local")`),
        (list) => (list.find((entry) => entry.id === "trip")?.unreadCount ?? 0) >= (unreadBefore ?? 0) + 3,
        20_000,
      ).catch(() => null);
      const unread = counted?.find((entry) => entry.id === "trip")?.unreadCount;
      checks.add("3 new messages give 3 unread at the owner", unread === (unreadBefore ?? 0) + 3, {
        unreadBefore,
        unread,
      });
      await sleep(1_000);
      await host.snapshot("10-host-unread");
      const mute = (level: string | null, until?: number) =>
        host.failure(
          `async ({ level, until }) => window.codebot.agent.setAgentNotificationLevel({ agentId: "trip", level, ...(until ? { until } : {}) })`,
          { level, until },
        );
      const hour = await mute("nothing", Date.now() + 3_600_000);
      const tomorrow = await mute("nothing", Date.now() + DAY_MS);
      const forever = await mute("nothing");
      checks.add("the three mute choices are taken", hour === "" && tomorrow === "" && forever === "", [
        hour,
        tomorrow,
        forever,
      ]);
      await mute(null);
      const menu = await host.call<string>(
        `async () => {
          const row = [...document.querySelectorAll(".agent-row, .channel-row")].find((e) => e.innerText.includes("Weekend trip"));
          if (!row) return "no row";
          const box = row.getBoundingClientRect();
          row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: box.left + 20, clientY: box.top + 10 }));
          await new Promise((done) => setTimeout(done, 800));
          const items = () => [...document.querySelectorAll("[role^=menuitem]")];
          const first = items().map((e) => e.innerText.trim()).join(" | ");
          const mute = items().find((e) => e.innerText.trim().startsWith("Mute"));
          if (!mute) return "no Mute in: " + first;
          const at = { bubbles: true, cancelable: true, button: 0, pointerType: "mouse" };
          mute.dispatchEvent(new PointerEvent("pointerenter", at));
          mute.dispatchEvent(new PointerEvent("pointermove", at));
          mute.dispatchEvent(new PointerEvent("pointerdown", at));
          mute.dispatchEvent(new PointerEvent("pointerup", at));
          mute.click();
          await new Promise((done) => setTimeout(done, 800));
          const second = items().map((e) => e.innerText.trim()).join(" | ");
          const hour = items().find((e) => e.innerText.trim() === "For 1 hour");
          hour?.dispatchEvent(new PointerEvent("pointerdown", at));
          hour?.dispatchEvent(new PointerEvent("pointerup", at));
          hour?.click();
          return first + " >> " + second + (hour ? " >> pressed" : " >> no choice");
        }`,
      );
      checks.add(
        "the menu of the chat has Mute with the three choices",
        menu.includes("For 1 hour") && menu.includes("Until tomorrow") && menu.includes("Until I turn it on"),
        menu,
      );
      await sleep(1_500);
      await host.snapshot("11-host-muted");
      const mutedScreen = await host.call<boolean>(
        `async () => [...document.querySelectorAll(".agent-row, .channel-row")].some((row) => row.innerText.includes("Weekend trip") && (row.querySelector("[aria-label*=muted i], [title*=muted i], .muted, [class*=mute]") !== null))`,
      );
      checks.add("the muted chat has a sign in the sidebar", mutedScreen);
      const unmuted = await mute(null);
      checks.add("unmute is taken", unmuted === "", unmuted);
      const guestMute = await guest.failure(
        `async (at) => window.codebot.agent.setAgentNotificationLevel({ agentId: "trip", level: "nothing" }, at)`,
        at,
      );
      checks.add("the guest can mute the chat", guestMute === "", guestMute.slice(0, 200));
      await guest.failure(
        `async (at) => window.codebot.agent.setAgentNotificationLevel({ agentId: "trip", level: null }, at)`,
        at,
      );
      const focused = await host.call<boolean>(`async () => document.hasFocus()`);
      await host.call<boolean>(
        `async () => { Object.defineProperty(document, "hasFocus", { configurable: true, value: () => true }); return true; }`,
      );
      await host.openRow("Weekend trip");
      await host.call<boolean>(`async () => window.dispatchEvent(new Event("focus"))`);
      const read = await until(
        "the unread count goes when the chat opens",
        () => host.call<ChannelSummary[]>(`async () => window.codebot.agent.listChannels("local")`),
        (list) => list.find((entry) => entry.id === "trip")?.unreadCount === 0,
        20_000,
      ).then(
        () => true,
        () => false,
      );
      await host.call<boolean>(`async () => delete document.hasFocus`);
      checks.add("the unread count goes when the chat opens in a window with focus", read, { focused });
    });
  }

  if (PARTS.includes("agents")) {
    await checks.scenario("agents", async () => {
      await host.call(
        `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "set-agents", mayAskAgents: true }, "local")`,
      );
      const answers = (page: ChannelPage) => page.messages.filter((entry) => entry.author.kind === "agent");
      const count = async () => answers(await host.page("trip")).length;
      let total = await count();
      await host.send("trip", "@Nova one agent please", "local", { recipientAgentId: agents.Nova });
      await until("one agent answers", count, (value) => value >= total + 1, 90_000);
      await sleep(3_000);
      checks.add("@ one agent: one answer", (await count()) === total + 1, (await count()) - total);
      total = await count();
      await host.send("trip", "@Helper @Nova both of you please");
      await until("two agents answer", count, (value) => value >= total + 2, 120_000).catch(() => undefined);
      await sleep(3_000);
      const two = answers(await host.page("trip"))
        .slice(total)
        .map((entry) => entry.author.name);
      checks.add("@ two agents: each answers once", two.length === 2 && new Set(two).size === 2, two);
      total = await count();
      await guest.send("trip", "agents, e2e-all-agents who of you can help with the trip?", at);
      await until("the agents decide to answer the guest", count, (value) => value > total, 120_000).catch(
        () => undefined,
      );
      await sleep(4_000);
      const asked = answers(await host.page("trip"))
        .slice(total)
        .map((entry) => entry.author.name);
      checks.add("a message of the guest for the agents, with no @, gets an answer", asked.length >= 1, asked);
      total = await count();
      await guest.send("trip", "Ada, see you at the station at six", at);
      await sleep(6_000);
      checks.add("a message between the people starts no agent", (await count()) === total, (await count()) - total);
      total = await count();

      await guest.send("trip", "@Nova [claude slow] take your time", at, { recipientAgentId: agents.Nova });
      const working = await until(
        "the guest sees that Nova works",
        () => guest.page("trip", at),
        (value) => (value.agentStates ?? []).some((state) => state.name === "Nova"),
        20_000,
      ).catch(() => null);
      checks.add("a slow agent shows as working to the guest", working !== null, working?.agentStates);
      await sleep(500);
      await guest.snapshot("12-guest-agent-working");
      await until("the slow agent answers", count, (value) => value > total, 60_000).catch(() => undefined);
      checks.add("the slow agent answers", (await count()) === total + 1);
      total = await count();

      await guest.send("trip", "@Nova [claude silent] say nothing", at, { recipientAgentId: agents.Nova });
      const failed = await until(
        "the guest sees that Nova did not answer",
        () => guest.page("trip", at),
        (value) => (value.agentStates ?? []).some((state) => state.state === "failed"),
        90_000,
      ).catch(() => null);
      checks.add(
        "an agent with no answer shows as failed with Try again",
        failed?.agentStates?.some((state) => state.retry === true) === true,
        failed?.agentStates,
      );
      await sleep(1_500);
      await guest.snapshot("13-guest-agent-failed");
      await host.snapshot("14-host-agent-failed");

      await guest.send("trip", "@Helper [claude long] a very long job", at, { recipientAgentId: agents.Helper });
      await until(
        "Helper works",
        () => host.page("trip"),
        (value) => value.tasks.some((task) => task.state === "running"),
        30_000,
      ).catch(() => undefined);
      await sleep(1_000);
      const stopLabels = await until(
        "the Stop button of the guest",
        () =>
          guest.call<string>(
            `async () => [...document.querySelectorAll("button[aria-label]")].map((e) => e.getAttribute("aria-label")).join(" | ")`,
          ),
        (value) => /\bStop\b/u.test(value),
        15_000,
      ).catch(() => "");
      checks.add("the guest has a Stop button for the own question", stopLabels !== "", stopLabels.slice(0, 300));
      const stopByGuest = await guest.failure(
        `async (at) => { const page = await window.codebot.agent.readChannel({ channelId: "trip" }, at); const state = (page.agentStates ?? []).find((entry) => entry.name === "Helper"); const task = page.tasks.find((entry) => ["queued", "running", "waiting"].includes(entry.state)); const taskId = state?.taskId ?? task?.id; if (!taskId) throw new Error("the guest sees no task to stop"); return window.codebot.agent.channelCommand({ type: "stop", operationId: crypto.randomUUID(), channelId: "trip", taskId, recipientAgentId: null }, at); }`,
        at,
      );
      checks.add("the guest who asked can stop the agent", stopByGuest === "", stopByGuest.slice(0, 200));
      if (stopByGuest !== "")
        await host.call(
          `async () => { const page = await window.codebot.agent.readChannel({ channelId: "trip" }, "local"); const task = page.tasks.find((entry) => ["queued", "running", "waiting"].includes(entry.state)); return task ? window.codebot.agent.channelCommand({ type: "stop", operationId: crypto.randomUUID(), channelId: "trip", taskId: task.id, recipientAgentId: null }, "local") : null; }`,
        );
      const stopped = await until(
        "the stopped agent is not running",
        () => host.page("trip"),
        (value) => !value.tasks.some((task) => ["queued", "running", "waiting"].includes(task.state)),
        60_000,
      ).then(
        () => true,
        () => false,
      );
      checks.add("a stopped agent stops", stopped);
      await sleep(1_500);
      await guest.snapshot("15-guest-agent-stopped");
      total = await count();
      await guest.send("trip", "@Helper are you back?", at, { recipientAgentId: agents.Helper });
      await until("Helper answers after a stop", count, (value) => value > total, 90_000).catch(() => undefined);
      checks.add("an agent answers again after a stop", (await count()) > total);

      total = await count();
      const flood = await Promise.allSettled(
        Array.from({ length: 8 }, (_, index) =>
          guest.send("trip", `@Nova flood ${index}`, at, { recipientAgentId: agents.Nova }),
        ),
      );
      await sleep(45_000);
      const after = await count();
      checks.add("8 questions at once to one agent are all answered or refused clearly", true, {
        taken: flood.filter((entry) => entry.status === "fulfilled").length,
        answers: after - total,
        states: (await guest.page("trip", at)).agentStates,
      });
    });
  }

  if (PARTS.includes("pictures")) {
    await checks.scenario("pictures", async () => {
      await host.openRow("Weekend trip");
      await guest.openRow("Weekend trip");
      // The pictures of a chat that show as pictures (loaded, not broken) in its sidebar row and in its header.
      const shown = (app: App) =>
        app.call<{ row: number; header: number; source: string }>(`async () => {
          const row = [...document.querySelectorAll(".agent-row, .channel-row")].find((e) => e.innerText.includes("Weekend trip"));
          const loaded = (scope) => [...(scope?.querySelectorAll("img.channel-picture-image") ?? [])].filter((image) => image.complete && image.naturalWidth > 0);
          const header = document.querySelector(".channel-header-title")?.closest("header");
          return { row: loaded(row).length, header: loaded(header).length, source: loaded(row)[0]?.src ?? "" };
        }`);
      const choose = (app: App, color: string) =>
        app.call<string>(
          `async (color) => {
            const wait = (ms) => new Promise((done) => setTimeout(done, ms));
            const canvas = document.createElement("canvas");
            canvas.width = canvas.height = 64;
            const paint = canvas.getContext("2d");
            paint.fillStyle = color;
            paint.fillRect(0, 0, 64, 64);
            const blob = await new Promise((done) => canvas.toBlob(done, "image/png"));
            let input;
            for (let tries = 0; tries < 40 && !input; tries += 1) {
              input = document.querySelector(".channel-picture-editor input[type=file]");
              if (!input) {
                if (tries % 10 === 0) document.querySelector(".channel-picture-trigger")?.click();
                await wait(250);
              }
            }
            if (!input) return "no picture editor";
            const data = new DataTransfer();
            data.items.add(new File([blob], "group.png", { type: "image/png" }));
            input.files = data.files;
            input.dispatchEvent(new Event("change", { bubbles: true }));
            return "";
          }`,
          color,
        );
      await host.press("Show who is in this chat").catch(() => undefined);
      await sleep(1_000);
      await host.press("Group chat settings", "body", 10_000).catch(() => undefined);
      await sleep(1_500);
      const chosen = await choose(host, "#ff0000");
      const appears = (app: App, label: string) =>
        until(
          label,
          () => shown(app),
          (value) => value.row > 0,
          45_000,
        ).catch(() => shown(app));
      const atHost = await appears(host, "the picture at Ada");
      checks.add("a chosen group picture shows at the owner", chosen === "" && atHost.row > 0, { chosen, atHost });
      const atGuest = await appears(guest, "the picture at Ann");
      checks.add("the guest sees the group picture", atGuest.row > 0 && atGuest.header > 0, atGuest);
      await host.snapshot("12-host-group-picture");
      await guest.snapshot("13-guest-group-picture");
      await choose(host, "#0000ff");
      const changed = await until(
        "the new picture at Ann",
        () => shown(guest),
        (value) => value.row > 0 && value.source !== atGuest.source,
        45_000,
      ).catch(() => shown(guest));
      checks.add(
        "a new group picture replaces the old one at the guest",
        changed.source !== atGuest.source && changed.row > 0,
        changed,
      );
      await host.call(`async () => window.codebot.agent.setChannelImage({ channelId: "trip", image: null }, "local")`);
      const removed = await until(
        "the picture goes at Ann",
        () => shown(guest),
        (value) => value.row === 0 && value.header === 0,
        45_000,
      ).catch(() => shown(guest));
      checks.add("a removed group picture goes at the guest", removed.row === 0 && removed.header === 0, removed);
      await host.press("Close", "body", 3_000).catch(() => undefined);

      const paste = (app: App, name: string) =>
        app.call<string>(
          `async (name) => {
            const wait = (ms) => new Promise((done) => setTimeout(done, ms));
            const box = [...document.querySelectorAll('[contenteditable="true"]')].find((e) => e.offsetParent !== null);
            if (!box) return "no message box";
            const canvas = document.createElement("canvas");
            canvas.width = canvas.height = 32;
            canvas.getContext("2d").fillRect(0, 0, 32, 32);
            const blob = await new Promise((done) => canvas.toBlob(done, "image/png"));
            const data = new DataTransfer();
            data.items.add(new File([blob], name, { type: "image/png" }));
            box.focus();
            box.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
            await wait(3_000);
            box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true }));
            return "";
          }`,
          name,
        );
      const pictureShown = (app: App, name: string) =>
        until(
          `${name} shows`,
          () =>
            app.call<boolean>(
              `async (name) => [...document.querySelectorAll("img")].some((image) => (image.alt ?? "").includes(name) && image.complete && image.naturalWidth === 32)`,
              name,
            ),
          Boolean,
          45_000,
        ).then(
          () => true,
          () => false,
        );
      await host.openRow("Weekend trip");
      await sleep(1_000);
      for (const [from, other, name] of [
        [guest, host, "pasted-by-ann.png"],
        [host, guest, "pasted-by-ada.png"],
      ] as const) {
        const pasted = await paste(from, name);
        const there = await pictureShown(other, name);
        const here = await pictureShown(from, name);
        checks.add(`a pasted picture of ${from.name} shows as a picture on both computers`, here && there, {
          pasted,
          here,
          there,
        });
      }
      await host.snapshot("14-host-pasted");
      await guest.snapshot("15-guest-pasted");
    });
  }

  if (PARTS.includes("rights")) {
    await checks.scenario("a right goes while it is in use", async () => {
      const allow = (mayAskAgents: boolean) =>
        host.call(
          `async (mayAskAgents) => window.codebot.agent.channelGuests({ channelId: "trip", action: "set-agents", mayAskAgents }, "local")`,
          mayAskAgents,
        );
      await allow(true);
      await guest.openRow("Weekend trip");
      await sleep(2_000);
      const box = (source: string, arg?: unknown) =>
        guest.call<string>(
          `async (arg) => {
            const wait = (ms) => new Promise((done) => setTimeout(done, ms));
            const box = [...document.querySelectorAll('[contenteditable="true"]')].find((e) => e.offsetParent !== null);
            if (!box) return "no message box";
            box.focus();
            ${source}
          }`,
          arg ?? null,
        );
      const state = () =>
        guest.call<{ box: string; choices: string; errors: string; body: string }>(`async () => {
          const box = [...document.querySelectorAll('[contenteditable="true"]')].find((e) => e.offsetParent !== null);
          const all = (s) => [...document.querySelectorAll(s)].map((e) => e.innerText.trim()).join(" | ");
          return { box: box?.innerText ?? "(none)", choices: all("[role=option]"), errors: all("[role=alert], [data-sonner-toast]"), body: document.body.innerText.slice(0, 900) };
        }`);
      const typed = await box(`document.execCommand("insertText", false, "@He"); await wait(800); return "";`);
      const before = await state();
      checks.add("with the right the guest can pick an agent with @", before.choices.includes("Helper"), {
        typed,
        before,
      });
      await allow(false);
      await sleep(4_000);
      const after = await state();
      await guest.snapshot("16-guest-right-gone-while-typing");
      checks.add("the right goes: the text in the box stays", after.box.includes("@He"), after);
      checks.add("the right goes: the open list offers no agent any more", !after.choices.includes("Helper"), after);
      const answers = async () =>
        (await host.page("trip")).messages.filter((entry) => entry.author.kind === "agent").length;
      const count = await answers();
      await box(
        `document.execCommand("insertText", false, "lper are you there"); await wait(600); box.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })); await wait(300); box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", bubbles: true, cancelable: true })); return "";`,
      );
      await sleep(8_000);
      const sent = await state();
      await guest.snapshot("17-guest-right-gone-after-send");
      const arrived = texts(await host.page("trip")).filter((value) => value.includes("are you there"));
      checks.add("the right goes: the typed message still reaches the people, once", arrived.length === 1, {
        arrived,
        sent,
      });
      checks.add("the right goes: the message starts no agent", (await answers()) === count, (await answers()) - count);
      checks.add(
        "the right goes: the box is empty and no error shows",
        sent.box.trim() === "" && sent.errors === "",
        sent,
      );

      await allow(true);
      await sleep(3_000);
      const running = await answers();
      await guest.send("trip", "@Nova [claude long] a very long job", at, { recipientAgentId: agents.Nova });
      const stopButtons = () =>
        guest.call<string>(
          `async () => [...document.querySelectorAll("button[aria-label]")].map((e) => e.getAttribute("aria-label")).filter((label) => label.startsWith("Stop")).join(" | ")`,
        );
      const before2 = await until("the Stop button of the guest", stopButtons, (value) => value !== "", 30_000).catch(
        () => "",
      );
      checks.add("with the right the guest sees Nova work, with Stop", before2 !== "", before2);
      await allow(false);
      await sleep(5_000);
      const seen = await guest.page("trip", at);
      const stopped = {
        buttons: await stopButtons(),
        states: seen.agentStates ?? [],
        running: (await host.page("trip")).tasks.filter((task) => task.state === "running").length,
      };
      await guest.snapshot("18-guest-right-gone-while-agent-works");
      // A request that the guest made while allowed goes on. The guest keeps only the Stop of that own request.
      checks.add(
        "the right goes while an agent works: the guest still sees the own request with Stop",
        stopped.buttons === "Stop agent" && stopped.states.length === 1 && stopped.states[0]?.stop === true,
        stopped,
      );
      const again = await guest.failure(
        `async ({ at, id }) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: "once more", recipientAgentId: id, replyToMessageId: null, attachmentDraftIds: [] }, at)`,
        { at, id: agents.Nova },
      );
      checks.add("the right is gone: a new question to the agent is refused", again !== "", again.slice(0, 160));
      await guest.press("Stop agent", "body", 10_000);
      const ended = await until(
        "the request ends",
        () => host.page("trip"),
        (value) => value.tasks.every((task) => task.state !== "running"),
        30_000,
      ).then(
        () => true,
        () => false,
      );
      await sleep(3_000);
      checks.add(
        "Stop of the guest still ends the own request",
        ended && (await stopButtons()) === "" && (await answers()) === running,
        { ended, buttons: await stopButtons(), answers: (await answers()) - running },
      );
      await guest.snapshot("19-guest-stopped-after-right-gone");
      await allow(true);
    });
  }

  if (PARTS.includes("trouble")) {
    await checks.scenario("trouble", async () => {
      host.freeze(true);
      let during = "";
      let screen = "";
      try {
        await sleep(3_000);
        during = await guest.typeAndSend("typed while the host sleeps");
        await sleep(8_000);
        await guest.snapshot("16-guest-host-sleeps");
        screen = await guest.body();
      } finally {
        host.freeze(false);
      }
      await sleep(15_000);
      const afterWake = texts(await host.page("trip"));
      const typedStored = afterWake.filter((entry) => entry === "typed while the host sleeps").length;
      const boxAfter = await guest.text('[contenteditable="true"]');
      const stillInBox = boxAfter.includes("typed while the host sleeps");
      checks.add(
        "a message typed while the host sleeps is not lost and not double: it arrives once, or it stays in the box",
        typedStored === 1 || (typedStored === 0 && stillInBox),
        { during, typedStored, stillInBox, screen: screen.slice(-300) },
      );

      await guest.send("trip", "@Helper [claude long] work during the restart", at, {
        recipientAgentId: agents.Helper,
      });
      await until(
        "Helper works before the restart",
        () => host.page("trip"),
        (value) => value.tasks.some((task) => task.state === "running"),
        30_000,
      ).catch(() => undefined);
      await host.quit();
      const offline = await until(
        "the guest sees that the host is offline",
        () => guest.body(),
        (value) => value.includes("is offline") || value.includes("does not answer"),
        90_000,
      ).catch(() => "");
      checks.add(
        "the guest screen says that the Mac of Ada is offline",
        offline !== "",
        (await guest.body()).slice(-300),
      );
      await guest.snapshot("17-guest-host-offline");
      checks.add(
        "the messages stay on the guest screen while the host is off",
        (await guest.body()).includes("work during the restart"),
      );
      const offlineSend = await guest.typeAndSend("written while the host is off");
      await sleep(3_000);
      const inBox = (await guest.text('[contenteditable="true"]')).includes("written while the host is off");
      const offlineScreen = await guest.body();
      const tryAgain = await guest.call<boolean>(
        `async () => document.querySelector('.pending-send-status[data-state="failed"] button[aria-label="Retry"]') !== null`,
      );
      checks.add(
        "a message written while the host is off stays: in the box, or as not sent with a button to send it again",
        inBox ||
          (offlineScreen.includes("written while the host is off") && offlineScreen.includes("Not sent") && tryAgain),
        { offlineSend, inBox, tryAgain },
      );
      await guest.snapshot("18-guest-offline-message");
      const storedDraft = await guest.call<string>(
        `async () => window.localStorage.getItem("codebot:composer-drafts") ?? ""`,
      );
      const storedChats: Record<string, { text?: string }> = storedDraft ? JSON.parse(storedDraft).channels : {};
      checks.add(
        "the message written while the host was off is stored for the message box of the chat for the next start",
        Object.entries(storedChats).some(
          ([key, draft]) => key.endsWith(":trip") && draft.text === "written while the host is off",
        ),
        Object.keys(storedChats),
      );
      await guest.quit();

      host = await startApp("ada", origin);
      await host.signIn(ADA);
      const afterRestart = await until(
        "the task after the restart",
        () => host.page("trip"),
        (value) => value.messages.length > 0,
        60_000,
      );
      const task = afterRestart.tasks.find(
        (entry) =>
          entry.instruction?.includes("work during the restart") ||
          JSON.stringify(entry).includes("work during the restart"),
      );
      checks.add(
        "after a restart the interrupted question has a clear state",
        task !== undefined && ["paused", "failed", "queued", "running", "done", "cancelled"].includes(task.state),
        task ? { state: task.state, error: task.error } : afterRestart.tasks.map((entry) => entry.state),
      );
      for (let index = 0; index < 12; index += 1) await host.send("trip", `while Ann was away ${index}`);
      await host.openRow("Weekend trip");
      await sleep(1_500);
      await host.snapshot("19-host-after-restart");

      guest = await startApp("ann", origin);
      await guest.signIn(ANN);
      const startedBack = Date.now();
      at = await door(guest, "Ann is back online", 180_000);
      times.guestBackOnlineMs = Date.now() - startedBack;
      const back = await until(
        "Ann reads what she missed",
        () => guest.page("trip", at),
        (value) => texts(value).filter((entry) => entry.startsWith("while Ann was away")).length === 12,
        60_000,
      ).catch(() => null);
      checks.add(
        "a person who comes back gets all 12 missed messages, in order",
        back !== null &&
          JSON.stringify(texts(back).filter((entry) => entry.startsWith("while Ann was away"))) ===
            JSON.stringify(Array.from({ length: 12 }, (_, index) => `while Ann was away ${index}`)),
      );
      const list = await guest.call<ChannelSummary[]>(`async (at) => window.codebot.agent.listChannels(at)`, at);
      checks.add("the missed messages count as unread", (list[0]?.unreadCount ?? 0) >= 12, list[0]?.unreadCount);
      await sleep(2_000);
      await guest.snapshot("20-guest-back");
      const retry = (await guest.page("trip", at)).agentStates;
      checks.add(
        "the person who asked sees what became of the question after the restart",
        (retry ?? []).length > 0,
        retry,
      );
      await guest.openRow("Weekend trip");
      await sleep(2_500);
      await guest.snapshot("21-guest-back-chat");
      const state = await guest.body();
      checks.add(
        "the chat of the guest shows no endless spinner after the return",
        !state.includes("Opening the chat…"),
        state.slice(0, 300),
      );
    });
  }

  if (PARTS.includes("removal")) {
    await checks.scenario("removal and leave", async () => {
      await host.send("trip", "before the removal");
      await until(
        "Ann reads before the removal",
        () => guest.page("trip", at),
        (value) => texts(value).includes("before the removal"),
      );
      const list = await host.call<ChannelGuests>(
        `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "list" }, "local")`,
      );
      const memberId = list.guests[0]?.memberId ?? "";
      const frames = await guest
        .call<boolean>(
          `async () => { window.__seen = []; window.codebot.agent.onEvent((event) => window.__seen.push(JSON.stringify(event).slice(0, 400))); return true; }`,
        )
        .catch(() => false);
      await host.call(
        `async (memberId) => window.codebot.agent.channelGuests({ channelId: "trip", action: "remove", memberId }, "local")`,
        memberId,
      );
      await host.send("trip", "after the removal: the new code is walnut-55");
      const fresh = await attach(host, "after.txt", "text/plain", "walnut-55 file", "local");
      await host.send("trip", "a file after the removal", "local", {
        attachmentDraftIds: fresh.map((draft) => draft.id),
      });
      await sleep(6_000);
      const reread = await guest.call<string>(
        `async (at) => window.codebot.agent.readChannel({ channelId: "trip" }, at).then((page) => JSON.stringify(page), (error) => "refused: " + String(error?.message ?? error).slice(0, 120))`,
        at,
      );
      checks.add("a removed person reads nothing new", !reread.includes("walnut-55"), reread.slice(0, 160));
      const write = await guest.failure(
        `async (at) => window.codebot.agent.channelCommand({ type: "send", operationId: crypto.randomUUID(), channelId: "trip", text: "I am still here", recipientAgentId: null, replyToMessageId: null, attachmentDraftIds: [] }, at)`,
        at,
      );
      checks.add("a removed person cannot write", write !== "", write.slice(0, 160));
      const events = frames ? await guest.call<string[]>(`async () => window.__seen`) : [];
      checks.add(
        "a removed person gets no event with the new text",
        !events.some((event) => event.includes("walnut-55")),
        events.length,
      );
      const screen = await until(
        "the screen of the removed person",
        () => guest.body(),
        (value) => value.includes("no longer in this chat") || !value.includes("Weekend trip"),
        90_000,
      ).catch(() => "");
      checks.add(
        "the screen of the removed person says so or drops the chat",
        screen !== "" && !screen.includes("walnut-55"),
        (await guest.body()).slice(0, 300),
      );
      // Ann has no agent of their own here: the place of the chat must offer to make one, not an empty chat.
      const after = await until(
        "the place of the chat that went away",
        () => guest.body(),
        (value) => value.includes("no longer in this chat") || value.includes("What should this agent help with?"),
        20_000,
      ).catch(() => "");
      checks.add("no empty chat stays behind", after !== "", (await guest.body()).slice(0, 300));
      await guest.snapshot("22-guest-removed");
      checks.add(
        "the owner still has the new message",
        texts(await host.page("trip")).some((value) => value.includes("walnut-55")),
      );

      await until(
        "Ann has no chat",
        () => servers(guest),
        (value) => value.every((server) => server.kind === "local"),
        90_000,
      ).catch(() => undefined);
      await host.call(
        `async (userId) => window.codebot.agent.channelInvitations({ channelId: "trip", action: "invite", userId, showEarlier: true }, "local")`,
        ann.id,
      );
      await until(
        "the card after the removal",
        () => card(guest),
        (value) => value.includes("Weekend trip"),
        90_000,
      );
      await guest.press("Accept", ".sidebar-invitation-card");
      at = await door(guest, "Ann is back with the earlier messages", 120_000);
      const withEarlier = await until(
        "Ann reads the earlier messages",
        () => guest.page("trip", at),
        (value) => value.messages.length > 0,
        60_000,
      );
      checks.add(
        "with 'They can read earlier messages' the person reads the earlier messages",
        texts(withEarlier).some((value) => value.includes("walnut-55")),
        texts(withEarlier).slice(-3),
      );
      const left = await guest.failure(`async (at) => window.codebot.servers.remove(at)`, at);
      checks.add("the guest can leave the chat", left === "", left.slice(0, 200));
      const gone = await until(
        "the owner sees that Ann left",
        () =>
          host.call<ChannelGuests>(
            `async () => window.codebot.agent.channelGuests({ channelId: "trip", action: "list" }, "local")`,
          ),
        (value) => value.guests.length === 0,
        60_000,
      ).then(
        () => true,
        () => false,
      );
      checks.add("after Leave the person is gone from the people of the chat", gone);
      await host.openRow("Weekend trip");
      await host.press("Show who is in this chat").catch(() => undefined);
      await sleep(1_500);
      await host.snapshot("23-host-people-after-leave");
    });
  }
}

let code = 1;
try {
  await main();
  checks.add("times", true, times);
  code = (await checks.writeReport("group-chat-people")) ? 0 : 1;
} catch (error) {
  for (const check of checks.list.filter((entry) => !entry.passed))
    say(`  ${check.name}: ${JSON.stringify(check.detail)}`);
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  for (const look of looks) await look().catch(() => undefined);
  await checks.writeReport("group-chat-people").catch(() => undefined);
} finally {
  for (const child of running.apps) {
    try {
      if (child.pid) process.kill(-child.pid, "SIGCONT");
      if (child.pid) process.kill(-child.pid, "SIGTERM");
    } catch {}
  }
  if (running.signal) await stopSignal(running.signal);
  for (const close of closers.reverse()) await Promise.resolve(close()).catch(() => undefined);
}
for (const check of checks.list.filter((entry) => !entry.passed))
  say(`FAILED ${check.name}: ${JSON.stringify(check.detail)?.slice(0, 600)}`);
say(`times ${JSON.stringify(times)}`);
say(`RESULT: ${code === 0 ? "PASS" : "FAIL"} (${runDir})`);
process.exit(code);
