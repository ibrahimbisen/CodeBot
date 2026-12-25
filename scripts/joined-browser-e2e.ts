// The browser panel of a joined computer, with a hidden host app and a hidden client app over the real WebRTC path:
// the tabs of the host, their live view, its input, files of the client computer for a page, the end of a view, and a
// sign-in on the client computer for a tab of the host. It also looks at the tabs of the own computer.
//
//   CODEBOT_CHROME_PATH=<a Chrome or headless shell> bun scripts/joined-browser-e2e.ts
//
// Environment: CODEBOT_E2E_SHELL_BIN (the app), CODEBOT_REMOTE_API_DIR (the Signal code), JB_OWN_ONLY=1 (one app, only
// the own computer), JB_HOST_SHELL or JB_CLIENT_SHELL (an app from before the files on one side: a page gets none).
import { createHash, randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { chromium } from "playwright-core";
import { Checks, freePort } from "./account-e2e-support";
import { say, sleep, stoppedByPageRule } from "./chat-e2e-support";
import { type AppHandle, until, World, waitForTurn } from "./server-connection-e2e/world";

interface Tab {
  id: string;
  url: string;
  title: string;
  userControl?: boolean;
}

interface Seen {
  changes: Array<{ serverId: string; tabs: string[]; activeTabId: string | null }>;
  states: Array<{ tabs: string[]; activeTabId: string | null }>;
  views: Array<{
    type: string;
    tabId: string;
    width?: number;
    height?: number;
    bytes?: number;
    reason?: string;
    state?: string;
    message?: string;
  }>;
}

const PAGE = `<!doctype html><meta charset="utf-8"><title>Page of the test</title>
<style>body{margin:0}button{position:fixed;inset:0 0 50% 0;width:100%}input{position:fixed;inset:50% 0 0 0;width:100%}</style>
<button onclick="fetch('/clicked')">Click</button>
<input oninput="fetch('/typed?'+encodeURIComponent(this.value))">`;

/** Three buttons, one under the other: several files, one file, a folder. The page tells the names and the contents. */
const FILES = `<!doctype html><meta charset="utf-8"><title>Files for the test</title>
<style>body{margin:0}button{position:fixed;left:0;width:100%;height:25%}</style>
<script>
const ask = (kind, options) => {
  const input = Object.assign(document.createElement("input"), { type: "file", ...options });
  input.oncancel = () => fetch("/none?" + kind);
  input.onchange = async () => {
    for (const file of input.files) {
      const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", await file.arrayBuffer()));
      const text = [...hash].map((byte) => byte.toString(16).padStart(2, "0")).join("");
      await fetch("/got?" + encodeURIComponent([kind, file.name, file.size, text].join("|")));
    }
  };
  input.click();
};
</script>
<button style="top:0" onclick="ask('several', { multiple: true })">Files</button>
<button style="top:25%" onclick="ask('one', {})">One file</button>
<button style="top:50%" onclick="ask('folder', { webkitdirectory: true })">A folder</button>
<button style="top:75%" onclick="fetch('/still')">Another button</button>`;

const LOGIN = `<!doctype html><meta charset="utf-8"><title>Sign in to the test</title>
<form method="post" action="/login"><input type="password" name="password" value="secret"></form>
<script>if (!navigator.userAgent.includes("Chrome")) setTimeout(() => document.forms[0].submit(), 3000)</script>`;
const HOME = `<!doctype html><meta charset="utf-8"><title>Home of the test</title>
<script>localStorage.setItem("token", localStorage.getItem("token") ?? "of the window")</script>
<p>Signed in</p>`;
const SESSION = "sid=of-the-window";

const ownOnly = process.env.JB_OWN_ONLY === "1";
const { JB_HOST_SHELL: hostShell, JB_CLIENT_SHELL: clientShell } = process.env;
const chrome = process.env.CODEBOT_CHROME_PATH ?? chromium.executablePath();
const checks = new Checks();
/** What the person chooses in each file window: the files, or the folder. */
const choices = mkdtempSync(join(tmpdir(), "joined-browser-files-"));
const files = [
  { name: "a note é.txt", content: Buffer.from("The text of the note") },
  { name: "large.bin", content: randomBytes(9_000_000) },
];
for (const { name, content } of files) writeFileSync(join(choices, name), content);
mkdirSync(join(choices, "a folder"));
const world = new World({
  ...(hostShell ? { hostShell } : {}),
  ...(clientShell ? { clientShell } : {}),
  appEnvironment: () => ({
    CODEBOT_CHROME_PATH: chrome,
    CODEBOT_BROWSER_SYSTEM: "0",
    CODEBOT_SHELL_TEST_OPEN_PATHS: [...files.map(({ name }) => name), "a folder"]
      .map((name) => join(choices, name))
      .join(delimiter),
  }),
});
const asked: string[] = [];
const site = createServer((request, response) => {
  const url = decodeURIComponent(request.url ?? "");
  asked.push(url);
  response.setHeader("Content-Type", "text/html");
  const signedIn = request.headers.cookie?.includes(SESSION) === true;
  if (url === "/login" && request.method === "POST") {
    response.setHeader("Set-Cookie", `${SESSION}; Path=/; HttpOnly; SameSite=Lax`);
    response.writeHead(303, { Location: "/home" }).end();
  } else if ((url === "/login" && signedIn) || (url === "/home" && !signedIn)) {
    response.writeHead(303, { Location: signedIn ? "/home" : "/login" }).end();
  } else {
    response.end(url === "/login" ? LOGIN : url === "/home" ? HOME : url === "/files" ? FILES : PAGE);
  }
});
const port = await freePort();
await new Promise<void>((ready) => site.listen(port, "127.0.0.1", ready));
const address = `http://127.0.0.1:${port}/`;

/** The page keeps the browser events that it gets. */
async function listen(app: AppHandle): Promise<void> {
  await app.call(`async () => {
    const seen = { changes: [], states: [], views: [] };
    window.browserSeen = seen;
    const ids = (tabs) => tabs.map((tab) => tab.id);
    let activeServer = "local";
    window.codebot.servers.onEvent((servers) => {
      activeServer = servers.find((server) => server.active)?.id ?? activeServer;
    });
    window.codebot.agent.onEvent((event) => {
      if (event.type === "browser-changed")
        seen.changes.push({ serverId: activeServer, tabs: ids(event.tabs), activeTabId: event.activeTabId });
    });
    window.codebot.browser.onDisplayState((state) =>
      seen.states.push({ tabs: ids(state.tabs), activeTabId: state.activeTabId }),
    );
    window.codebot.browser.onLiveViewEvent((event) => {
      if (event.type === "frame")
        void window.codebot.browser.sendLiveViewInput({ type: "ack", sequence: event.sequence });
      seen.views.push({
        type: event.type, tabId: event.tabId, width: event.width, height: event.height,
        bytes: event.image?.length, reason: event.reason, state: event.state, message: event.message,
      });
    });
    return true;
  }`);
}

const seen = (app: AppHandle) => app.call<Seen>(`async () => window.browserSeen`);
const open = (app: AppHandle, url: string) => app.call<Tab>(`async (url) => window.codebot.browser.open({ url })`, url);
const listTabs = (app: AppHandle) => app.call<Tab[]>(`async () => window.codebot.browser.listTabs()`);
const input = (app: AppHandle, inputs: object[]) =>
  app.call(
    `async (inputs) => {
      for (const input of inputs) await window.codebot.browser.sendLiveViewInput(input);
      return true;
    }`,
    inputs,
  );

async function reached(name: string, test: () => Promise<boolean> | boolean, detail: () => Promise<unknown> | unknown) {
  const end = Date.now() + 20_000;
  let passed = false;
  while (!passed && Date.now() < end) {
    passed = await test();
    if (!passed) await sleep(200);
  }
  checks.add(name, passed, passed ? undefined : await detail());
}

/** The errors of an unknown site: in a new tab, in an open tab, and in a tab that is gone. */
function reasonsOfBadAddresses(app: AppHandle): Promise<string[]> {
  return app.call(
    `async (address) => {
      const { browser } = window.codebot;
      const reason = (work) => work.then(() => "", (error) => String(error.message).replace(/^.*?\\bError(\\[ref:[^\\]]*\\])?: /, ""));
      const url = "http://nothing.invalid/";
      const tab = await browser.open({ url: address });
      const reasons = [await reason(browser.open({ url })), await reason(browser.navigate({ tabId: tab.id, url }))];
      for (const open of await browser.listTabs())
        if (open.id === tab.id || open.url === url) await browser.close(open.id);
      return [...reasons, await reason(browser.navigate({ tabId: tab.id, url }))];
    }`,
    address,
  );
}

async function ownComputer(app: AppHandle): Promise<void> {
  const tab = await open(app, address);
  await reached(
    "a new tab on the own computer shows in the browser panel",
    async () => (await seen(app)).changes.some((change) => change.tabs.includes(tab.id)),
    async () => (await seen(app)).changes,
  );
  await app.call(`async (id) => window.codebot.browser.close(id)`, tab.id);
  await reached(
    "a closed tab on the own computer leaves the browser panel",
    async () => (await seen(app)).changes.at(-1)?.tabs.includes(tab.id) === false,
    async () => (await seen(app)).changes,
  );
}

async function signInHere(client: AppHandle): Promise<void> {
  const tab = await open(client, `${address}login`);
  await client.call(
    `async (tab) => {
      window.browserSignIn = null;
      window.codebot.browser.openLocalSignIn({ tabId: tab.id, url: tab.url }).then(
        (answer) => { window.browserSignIn = answer; },
        (error) => { window.browserSignIn = { error: String(error) }; },
      );
      return true;
    }`,
    tab,
  );
  const answer = () => client.call<{ signedIn?: boolean; error?: string } | null>(`async () => window.browserSignIn`);
  await reached(
    "the app sees that the person signed in to the site on this computer",
    async () => (await answer())?.signedIn === true,
    async () => ({ answer: await answer(), asked }),
  );
  const finish = (input: { send: boolean; check: boolean }) =>
    client.call<{ cookies: number; signedIn: boolean } | null>(
      `async (input) => window.codebot.browser.finishLocalSignIn(input)`,
      input,
    );
  const sent = await finish({ send: true, check: true });
  checks.add("the sign-in goes to the tab of the host", sent?.signedIn === true && sent.cookies === 2, sent);
  const onHost = (await listTabs(world.host)).find((item) => item.id === tab.id);
  checks.add("the tab of the host shows the page after the sign-in", onHost?.url === `${address}home`, onHost);
  const again = await finish({ send: true, check: true });
  checks.add("the app keeps nothing of the sign-in after it was sent", again === null, again);
  await client.call(`async (id) => window.codebot.browser.close(id)`, tab.id);
}

const click = (y: number) =>
  ["down", "up"].map((action) => ({ type: "pointer", action, x: 0.5, y, button: "left", clickCount: 1 }));

/** The file buttons of a page of the host: the files come from the computer of the person. */
async function filesOfThePerson(client: AppHandle): Promise<void> {
  const tab = await open(client, `${address}files`);
  const from = (await seen(client)).views.length;
  const views = async () => (await seen(client)).views.slice(from);
  await client.call(`async (id) => window.codebot.browser.startLiveView(id)`, tab.id);
  await reached(
    "the live view shows the page with the file buttons",
    async () => (await views()).some((view) => view.type === "frame" && view.tabId === tab.id),
    views,
  );
  const got = (kind: string, { name, content }: (typeof files)[number]) =>
    `/got?${[kind, name, content.length, createHash("sha256").update(content).digest("hex")].join("|")}`;
  await input(client, click(0.125));
  if (hostShell || clientShell) {
    await sleep(3_000);
    await input(client, click(0.875));
    await reached(
      "with an older app on one side the page gets no file and goes on",
      () => asked.includes("/still") && !asked.some((url) => url.startsWith("/got")),
      () => asked,
    );
  } else {
    await reached(
      "the file button of a page gets the files of the computer of the person",
      () => files.every((file) => asked.includes(got("several", file))),
      async () => ({ asked, views: (await views()).filter((view) => view.type !== "frame") }),
    );
    await input(client, click(0.375));
    const [first] = files;
    await reached(
      "a button for one file gets one file",
      () => first !== undefined && asked.includes(got("one", first)),
      () => asked,
    );
    await input(client, click(0.625));
    await reached(
      "a folder does not go, the page hears that there is no file, and the person hears why",
      async () =>
        asked.includes("/none?folder") &&
        (await views()).some((view) => view.state === "failed" && Boolean(view.message?.startsWith("A folder cannot"))),
      async () => ({ asked, views: (await views()).filter((view) => view.type !== "frame") }),
    );
  }
  await client.call(`async () => window.codebot.browser.stopLiveView()`);
  await client.call(`async (id) => window.codebot.browser.close(id)`, tab.id);
}

async function linkOfTheAgent(client: AppHandle): Promise<void> {
  const url = `http://localhost:${port}/from-chat`;
  await client.call(`async () => {
    const agent = await window.codebot.agent.createAgent({
      name: "Linda", description: "Makes pages", avatarSeed: "linda", avatarHue: null, avatarColor: null,
      initialMessage: "Hello Linda.", provider: "codex", model: "gpt-5.5",
    });
    window.agentOfTheLink = agent.id;
  }`);
  const press = (label: string, find: string) =>
    until(
      label,
      () => client.call<boolean>(`async () => { const found = ${find}; found?.click(); return Boolean(found); }`),
      (done) => done,
    );
  await press(
    "the chat of the agent",
    `[...document.querySelectorAll(".agent-row")].find((row) => row.innerText.includes("Linda"))`,
  );
  await client.call(
    `async (url) => window.codebot.agent.sendMessage({ agentId: window.agentOfTheLink, text: "your page is " + url })`,
    url,
  );
  await press(
    "the link in the chat",
    `document.querySelector('a.message-link[href^="http://localhost:${port}/from-chat"]')`,
  );
  await reached(
    "a link to a page of the other computer opens in the browser of the agent there",
    async () => (await listTabs(world.host)).some((item) => item.url === url) && asked.includes("/from-chat"),
    async () => ({ tabs: await listTabs(world.host), asked }),
  );
  await reached(
    "the browser panel shows that page",
    () => client.call<boolean>(`async () => Boolean(document.querySelector(".browser-panel"))`),
    () => client.call<string>(`async () => document.body.innerText.slice(-600)`),
  );
}

async function joinedComputer(client: AppHandle): Promise<void> {
  const servers = await until(
    "the client app lists the host",
    () => client.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind !== "local" && item.state === "online"),
    90_000,
  );
  const id = servers.find((server) => server.kind !== "local")?.id ?? "";
  await client.call(`async (id) => { await window.codebot.servers.select(id); return true; }`, id);
  const before = await listTabs(client);
  checks.add("the browser panel of a joined computer has no tab of the own computer", before.length === 0, before);
  const tab = await open(client, address);
  const onHost = await listTabs(world.host);
  checks.add(
    "a tab that the joined computer opens is on the host",
    onHost.some((item) => item.id === tab.id),
    onHost,
  );
  await reached(
    "the joined computer hears a change of the tabs of the host",
    async () => {
      const now = await seen(client);
      return [now.changes, now.states].every((events) => events.at(-1)?.tabs.includes(tab.id));
    },
    () => seen(client),
  );
  await client.call(`async (id) => window.codebot.browser.takeControl(id)`, tab.id);
  await reached(
    "the control of a tab shows on both computers",
    async () => {
      const lists = await Promise.all([listTabs(client), listTabs(world.host)]);
      return lists.every((tabs) => tabs.find((item) => item.id === tab.id)?.userControl === true);
    },
    () => Promise.all([listTabs(client), listTabs(world.host)]),
  );
  await client.call(`async (id) => window.codebot.browser.startLiveView(id)`, tab.id);
  await reached(
    "the live view shows the page of the host",
    async () => (await seen(client)).views.some((view) => view.type === "frame" && (view.bytes ?? 0) > 100),
    () => seen(client),
  );
  await input(client, click(0.25));
  await reached(
    "a click in the live view reaches the page",
    () => asked.includes("/clicked"),
    () => asked,
  );
  await input(client, [
    ...click(0.75),
    { type: "key", action: "down", key: "h", code: "KeyH", modifiers: 0 },
    { type: "key", action: "char", key: "h", code: "KeyH", text: "h", modifiers: 0 },
    { type: "key", action: "up", key: "h", code: "KeyH", modifiers: 0 },
    { type: "paste", text: "ello" },
  ]);
  await reached(
    "keys and a paste in the live view reach the page",
    () => asked.includes("/typed?hello"),
    () => asked,
  );
  const dropped = await client.call<string>(
    `async () => window.codebot.browser.dropLiveViewFiles([new File(["x"], "x.txt")], { x: 0.5, y: 0.5 })
      .then(() => "no reason", (error) => error.message)`,
  );
  checks.add("a file that the person did not drop does not go to the page", dropped !== "no reason", dropped);
  await client.call(`async () => window.codebot.browser.stopLiveView()`);
  await filesOfThePerson(client);
  await world.host.call(
    `async (id) => {
      const { browser } = window.codebot;
      await browser.activate(id);
      await browser.setVisible({ visible: true, target: "main", bounds: { x: 0, y: 0, width: 640, height: 480 } });
      await browser.startLiveView(id);
    }`,
    tab.id,
  );
  await reached(
    "the window of the host shows the same tab",
    async () => (await seen(world.host)).views.some((view) => view.type === "frame"),
    () => seen(world.host),
  );
  await sleep(1_000);
  const views = (await seen(client)).views.length;
  await client.call(`async (id) => window.codebot.browser.startLiveView(id)`, tab.id);
  await reached(
    "a second live view of the tab shows a picture while the host shows the tab too",
    async () => (await seen(client)).views.slice(views).some((view) => view.type === "frame"),
    async () => (await seen(client)).views.slice(-5),
  );
  await world.host.call(`async (id) => window.codebot.browser.close(id)`, tab.id);
  await reached(
    "a tab that closes on the host ends the live view with a reason",
    async () => (await seen(client)).views.some((view) => view.type === "stopped" && Boolean(view.reason)),
    async () => (await seen(client)).views.slice(-5),
  );
  const there = await reasonsOfBadAddresses(client);
  const here = await reasonsOfBadAddresses(world.host);
  const same = there
    .slice(0, 2)
    .every((reason, index) => reason.includes("net::ERR_NAME_NOT_RESOLVED") && reason === here[index]);
  checks.add("a page that cannot open gives the same reason as on the own computer", same, { there, here });
  checks.add("a tab that is gone gives a reason", there[2] === "Browser tab not found.", { there, here });
  await signInHere(client);
  await linkOfTheAgent(client);
  await client.call(`async () => { await window.codebot.servers.select("local"); return true; }`);
  await ownComputer(client);
}

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  if (ownOnly) {
    await world.startHost();
    await listen(world.host);
    await checks.scenario("the own computer", () => ownComputer(world.host));
  } else {
    await world.startHost();
    const client = await world.startClientApp();
    await world.signInApp(client, world.owner, false);
    await listen(client);
    await listen(world.host);
    await checks.scenario("a joined computer", () => joinedComputer(client));
  }
  checks.add("the page rule stops nothing on these pages", stoppedByPageRule().length === 0, stoppedByPageRule());
  passed = await checks.writeReport("joined-browser");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
  site.close();
  rmSync(choices, { recursive: true, force: true });
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);
