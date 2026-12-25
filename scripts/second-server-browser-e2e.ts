// The browser for the agents of a second server on one computer, in the hidden app: a page, its live view, a click and
// typed text, the browser tool of an agent, a sign-in that stays after a restart, and the delete of the server. The two
// servers must not see the tabs or the sign-ins of each other, and a member has the same rights on both.
//
//   CODEBOT_CHROME_PATH=<a Chrome or headless shell> bun scripts/second-server-browser-e2e.ts
//
// Environment: as `server-connection-e2e.ts`. The server is one more process of the app: the test takes both places for
// hidden copies.
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync } from "node:fs";
import { createServer, type ServerResponse } from "node:http";
import { join } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { chromium } from "playwright-core";
import { Checks, freePort, textField } from "./account-e2e-support";
import { say, sleep } from "./chat-e2e-support";
import { until, World, waitForTurn } from "./server-connection-e2e/world";

interface Tab {
  id: string;
  url: string;
  title: string;
  ownerAgentId: string | null;
}

interface View {
  type: string;
  tabId: string;
  bytes?: number;
  reason?: string;
}

const NAME = "Second studio";
const MEMBER = "Max Member";
const AGENT = "Studio helper";
const PAGE = `<!doctype html><meta charset="utf-8"><title>Page of the test</title>
<style>body{margin:0;background:#f7c948}button{position:fixed;inset:0 0 50% 0;width:100%;font:700 48px sans-serif}
input{position:fixed;inset:50% 0 0 0;width:100%;font:700 48px sans-serif}</style>
<button onclick="fetch('/clicked')">Click</button>
<input oninput="fetch('/typed?'+encodeURIComponent(this.value))">`;

const checks = new Checks();
const chrome = process.env.CODEBOT_CHROME_PATH ?? chromium.executablePath();
let trash = "";
const world = new World({
  noClientApp: true,
  appEnvironment: () => ({
    CODEBOT_CHROME_PATH: chrome,
    CODEBOT_BROWSER_SYSTEM: "0",
    CODEBOT_SHELL_TEST_TRASH_DIR: trash,
  }),
});
const asked: Array<{ url: string; cookie: string }> = [];
const page = (response: ServerResponse) => {
  response.setHeader("Content-Type", "text/html");
  response.end(PAGE);
};
const site = createServer((request, response) => {
  const url = decodeURIComponent(request.url ?? "");
  asked.push({ url, cookie: request.headers.cookie ?? "" });
  if (url.startsWith("/sign-in-as-"))
    response.setHeader("Set-Cookie", `who=${url.slice("/sign-in-as-".length)}; Path=/; Max-Age=86400; SameSite=Lax`);
  page(response);
});
const port = await freePort();
await new Promise<void>((ready) => site.listen(port, "127.0.0.1", ready));
const address = (path: string) => `http://127.0.0.1:${port}/${path}`;
const visit = (path: string) => asked.findLast((item) => item.url === `/${path}`);

const app = () => world.host;
const select = (id: string) =>
  app().call(`async (id) => { await window.codebot.servers.select(id); return true; }`, id);
const open = (path: string) => app().call<Tab>(`async (url) => window.codebot.browser.open({ url })`, address(path));
const listTabs = () => app().call<Tab[]>(`async () => window.codebot.browser.listTabs()`);
const input = (inputs: object[]) =>
  app().call(
    `async (inputs) => {
      for (const input of inputs) await window.codebot.browser.sendLiveViewInput(input);
      return true;
    }`,
    inputs,
  );
const watchViews = () =>
  app().call(`async () => {
    window.browserViews = [];
    window.codebot.browser.onLiveViewEvent((event) => {
      if (event.type === "frame") void window.codebot.browser.sendLiveViewInput({ type: "ack", sequence: event.sequence });
      window.browserViews.push({ type: event.type, tabId: event.tabId, bytes: event.image?.length, reason: event.reason });
    });
    return true;
  }`);
const views = () => app().call<View[]>(`async () => window.browserViews`);

async function reached(name: string, test: () => Promise<boolean> | boolean, detail: () => Promise<unknown> | unknown) {
  const end = Date.now() + 20_000;
  let passed = false;
  while (!passed && Date.now() < end) {
    passed = await test();
    if (!passed) await sleep(200);
  }
  checks.add(name, passed, passed ? undefined : await detail());
}

const shows = (tab: Tab) =>
  reached(
    "the live view shows the page of the second server",
    async () =>
      (await views()).some((view) => view.type === "frame" && view.tabId === tab.id && (view.bytes ?? 0) > 100),
    views,
  );

/** The browser processes that use a folder of the server. */
const browsersOf = (folder: string) =>
  execFileSync("ps", ["-axo", "pid=,command="], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 })
    .split("\n")
    .filter((line) => line.includes(`--user-data-dir=${folder}`)).length;

async function picture(name: string): Promise<void> {
  const out = join(import.meta.dirname, "..", ".codebot-build", "second-server-browser");
  mkdirSync(out, { recursive: true });
  await app()
    .call(`async (name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`, name)
    .then(() => copyFileSync(join(app().dir, "reports", `${name}.png`), join(out, `${name}.png`)))
    .catch((error) => say(`no picture ${name}: ${String(error).slice(0, 200)}`));
}

/** The chat of the agent, then the browser of the side panel in its large view. */
async function openInWindow(): Promise<string> {
  await until(
    `the chat of ${AGENT}`,
    () =>
      app().call<boolean>(
        `async (name) => {
          const row = [...document.querySelectorAll(".agent-row")].find((item) => item.innerText.includes(name));
          row?.click();
          return Boolean(row);
        }`,
        AGENT,
      ),
    Boolean,
  );
  return app().call<string>(`async () => {
    const wait = (ms) => new Promise((done) => setTimeout(done, ms));
    const visible = (element) => element.checkVisibility() && element.getBoundingClientRect().width > 0;
    const find = async (selector, test = () => true) => {
      for (let turn = 0; turn < 40; turn += 1) {
        const found = [...document.querySelectorAll(selector)].filter(visible).find(test);
        if (found) return found;
        await wait(200);
      }
      return undefined;
    };
    if (![...document.querySelectorAll(".browser-panel:not(.side-panel-empty)")].some(visible)) {
      if (!(await find(".side-panel-launcher .side-panel-launch"))) document.querySelector(".side-panel-toggle")?.click();
      const launch = await find(".side-panel-launcher .side-panel-launch", (item) => /Browser/.test(item.getAttribute("aria-label") || item.innerText));
      if (!launch) return "no browser in the side panel";
      launch.click();
    }
    const tile = await find(".browser-preview-open");
    if (!tile) return "no tab in the browser panel";
    tile.click();
    const canvas = await find(".browser-full-view canvas", (item) => !item.hidden && item.width > 0);
    return canvas ? "shown" : "the live view shows no picture: " + document.querySelector(".browser-full-view")?.innerText;
  }`);
}

const ROUTES: Array<[string, string, object | null]> = [
  ["GET", "/v1/browser/tabs", null],
  ["GET", "/v1/browser/display", null],
  ["GET", "/v1/browser/control", null],
  ["POST", "/v1/browser/open", { url: "https://example.com/" }],
  ["POST", "/v1/browser/activate", { tabId: "none" }],
  ["POST", "/v1/browser/close", { tabId: "none" }],
  ["POST", "/v1/browser/user-control/take", { tabId: "none" }],
  ["POST", "/v1/browser/view/sessions", { tabId: "none" }],
  ["POST", "/v1/browser/sign-in", { tabId: "none", cookies: [] }],
  ["GET", "/v1/admin/browser-profiles", null],
];

/** What each browser route answers to a member. */
async function rightsOn(target: { hostId: string; hostKey: string }): Promise<string[]> {
  world.targets.set(MEMBER, target);
  const read = await world.readsAgents(MEMBER, "", 60_000);
  if (!read.ok) return [`no connection: ${read.last}`];
  const answers: string[] = [];
  for (const [method, path, body] of ROUTES) {
    const answer = await world.ask(MEMBER, method, path, body === null ? null : JSON.parse(JSON.stringify(body)));
    answers.push(`${method} ${path} ${answer.ok ? answer.status : answer.error}`);
  }
  return answers;
}

async function invite(hostId: string, token: string): Promise<void> {
  const created = await world.api(`/v2/remote/hosts/${hostId}/invites`, world.owner.token, {
    role: "member",
    permanent: false,
  });
  await world.api("/v2/remote/invites/accept", token, { token: textField(created.body, "token") });
}

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  trash = join(world.runDir, "trash");
  mkdirSync(trash);
  await world.startHost();
  await world.startPage();
  await watchViews();

  const own = await open("sign-in-as-first");
  await reached("the first server opens a page", () => visit("sign-in-as-first") !== undefined, listTabs);

  const server = await world.secondServer(app(), NAME);
  const servers = join(app().dir, "user-data", "local-servers");
  const folder = join(servers, readdirSync(servers)[0] ?? "");
  await select(server);
  const offered = await app().call<string[]>(
    `async (id) => (await window.codebot.servers.list()).find((item) => item.id === id)?.compatibility?.capabilities ?? []`,
    server,
  );
  checks.add(
    "the second server offers a browser",
    ["browser-control", "browser-view"].every((name) => offered.includes(name)),
    offered.filter((name) => name.startsWith("browser")),
  );
  checks.add("it does not show the tab of the first server", (await listTabs()).length === 0, await listTabs());
  const tab = await open("sign-in-as-second");
  await open("who").then((other) => app().call(`async (id) => window.codebot.browser.close(id)`, other.id));
  await reached(
    "a page of the second server keeps its sign-in",
    () => visit("who")?.cookie === "who=second",
    () => asked,
  );
  checks.add(
    "its first page got nothing of the first server",
    visit("sign-in-as-second")?.cookie === "",
    visit("sign-in-as-second"),
  );

  await app().call(`async (id) => window.codebot.browser.startLiveView(id)`, tab.id);
  await shows(tab);
  const click = (y: number) =>
    ["down", "up"].map((action) => ({ type: "pointer", action, x: 0.5, y, button: "left", clickCount: 1 }));
  await input(click(0.25));
  await reached(
    "a click in the live view reaches the page",
    () => visit("clicked") !== undefined,
    () => asked,
  );
  await input([...click(0.75), { type: "paste", text: "hello" }]);
  await reached(
    "typed text reaches the page",
    () => visit("typed?hello") !== undefined,
    () => asked,
  );
  await app().call(`async () => window.codebot.browser.stopLiveView()`);

  const kept = await app().call<{ first: string; second: string; key: [boolean, boolean] }>(
    `async (server) => {
      const { vault, hostAdmin } = window.codebot;
      await vault.hostSave({ kind: "apiKey", id: null, name: "STUDIO_KEY", notes: "", key: "studio" }, server);
      await hostAdmin.setBrowserTabLimit(7, server);
      const limit = async (id) => JSON.stringify(await hostAdmin.getBrowserTabLimit(id));
      const hasKey = async (id) => JSON.stringify(await vault.hostList(id)).includes("STUDIO_KEY");
      return { first: await limit("local"), second: await limit(server), key: [await hasKey("local"), await hasKey(server)] };
    }`,
    server,
  );
  checks.add("each server has its own tab limit", kept.second.includes("7") && !kept.first.includes("7"), kept);
  checks.add("each server has its own Vault", !kept.key[0] && kept.key[1], kept);

  await app().call(
    `async (name) => {
      const agent = await window.codebot.agent.createAgent({
        name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null,
        initialMessage: "Hello.", provider: "codex", model: "gpt-5.5",
      });
      window.studioAgent = agent.id;
      return true;
    }`,
    AGENT,
  );
  await app().call(
    `async (url) => window.codebot.agent.sendMessage({ agentId: window.studioAgent, text: "[tools marker=studio url=" + url + "]" })`,
    address("from-the-agent"),
  );
  await reached(
    "an agent of the second server opens a page with its browser tool",
    async () => {
      const agent = await app().call<string>(`async () => window.studioAgent`);
      return (await listTabs()).some((item) => item.url === address("from-the-agent") && item.ownerAgentId === agent);
    },
    async () => ({ tabs: await listTabs(), asked }),
  );
  const window = await openInWindow();
  await picture("1-second-server");
  checks.add("the window shows the browser of that agent", window === "shown", window);

  await select("local");
  const first = await listTabs();
  checks.add("the first server shows only its own tab", first.length === 1 && first[0]?.id === own.id, first);

  const member = await world.signUp(MEMBER, "max@example.com");
  await world.addPeer(MEMBER);
  const answer = await world.api("/v2/remote/hosts", world.owner.token);
  const hosts = isDynamicRecord(answer.body) && Array.isArray(answer.body.hosts) ? answer.body.hosts : [];
  const rights: string[][] = [];
  for (const host of hosts.filter(isDynamicRecord)) {
    await invite(textField(host, "hostId"), member.token);
    rights.push(
      await rightsOn({
        hostId: textField(host, "hostId"),
        hostKey: textField(host, "devicePublicKey").replaceAll("\\n", "\n"),
      }),
    );
  }
  checks.add(
    "a member has the same rights on both servers",
    rights.length === 2 &&
      rights[0]?.length === ROUTES.length &&
      JSON.stringify(rights[0]) === JSON.stringify(rights[1]),
    rights,
  );
  say(`rights of a member: ${rights[0]?.join(", ")}`);

  const before = asked.length;
  await app().quit();
  await world.startHostApp();
  await watchViews();
  await until(
    `${NAME} is online after the restart`,
    () => app().call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.id === server && item.state === "online"),
    90_000,
  );
  await select(server);
  await reached(
    "the tabs of the second server come back after a restart",
    async () => (await listTabs()).some((item) => item.id === tab.id),
    listTabs,
  );
  await open("after-the-restart");
  await reached(
    "the sign-in of the second server stays",
    () => asked.slice(before).find((item) => item.url === "/after-the-restart")?.cookie === "who=second",
    () => asked.slice(before),
  );
  await select("local");
  await open("first-after-the-restart");
  await reached(
    "the sign-in of the first server stays",
    () => visit("first-after-the-restart")?.cookie === "who=first",
    () => asked.slice(before),
  );

  const running = browsersOf(folder);
  await app().call(`async (id) => { await window.codebot.localServers.delete(id); return true; }`, server);
  checks.add("the browser of the second server ran in the folder of that server", running > 0, running);
  await reached(
    "the delete of the server ends its browser",
    () => browsersOf(folder) === 0,
    () => browsersOf(folder),
  );
  const thrown = readdirSync(trash);
  checks.add("its folder goes to the trash", !existsSync(folder) && thrown.length > 0, thrown);
  const left = await listTabs();
  checks.add(
    "the first server still has its tabs",
    left.some((item) => item.id === own.id),
    left,
  );
  passed = await checks.writeReport("second-server-browser");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
  site.close();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);
