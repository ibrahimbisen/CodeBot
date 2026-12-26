import { execFileSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { say, sleep, until } from "./chat-e2e-support";
import { type AppHandle, World, waitForTurn } from "./server-connection-e2e/world";

const AGENTS = Number(process.env.JS_AGENTS ?? "12");
const FILL_ROUNDS = Number(process.env.JS_FILL ?? "4");
const SWITCHES = Number(process.env.JS_SWITCHES ?? "200");
const DESKTOP_SECONDS = Number(process.env.JS_DESKTOP_SECONDS ?? "60");
const SWITCH_LIMIT_MS = 2_000;
const GROWTH_LIMIT_MB = 250;

const world: World = new World({
  appEnvironment: (name): Record<string, string> => {
    const screen = join(world.runDir, "screen");
    mkdirSync(screen, { recursive: true });
    return name === "host" ? { CODEBOT_SHELL_TEST_SCREEN: "picture", CODEBOT_SHELL_TEST_SCREEN_DIR: screen } : {};
  },
});
const failures: string[] = [];
const check = (name: string, ok: boolean, detail: unknown) => {
  say(`${ok ? "PASS" : "FAIL"} ${name} ${JSON.stringify(detail)}`);
  if (!ok) failures.push(name);
};
const run = (command: string, args: string[]) => execFileSync(command, args, { encoding: "utf8", maxBuffer: 64 << 20 });
function footprint(pid: number): number {
  const found = /Footprint: ([\d.]+) (KB|MB|GB)/u.exec(run("footprint", ["-p", String(pid)]));
  const scale = found?.[2] === "GB" ? 1024 : found?.[2] === "KB" ? 1 / 1024 : 1;
  return Math.round(Number(found?.[1] ?? 0) * scale);
}

const webProcesses = () =>
  run("ps", ["-axo", "pid=,comm="])
    .split("\n")
    .map((row) => /^\s*(\d+)\s+(.+)$/u.exec(row))
    .filter((row) => row !== null)
    .map((row) => ({ pid: Number(row[1]), name: row[2] ?? "" }))
    .filter((entry) => entry.name.includes("com.apple.WebKit."));
const owners = new Map<number, number[]>();

async function claim<T extends AppHandle>(start: () => Promise<T>): Promise<T> {
  const before = new Set(webProcesses().map((entry) => entry.pid));
  const app = await start();
  owners.set(
    app.child.pid ?? 0,
    webProcesses()
      .map((entry) => entry.pid)
      .filter((pid) => !before.has(pid)),
  );
  return app;
}

function memory(app: AppHandle) {
  const root = app.child.pid ?? 0;
  const owned = webProcesses().filter((entry) => owners.get(root)?.includes(entry.pid));
  const largest = (part: string) =>
    Math.max(0, ...owned.filter((entry) => entry.name.endsWith(part)).map((entry) => footprint(entry.pid)));
  return { window: largest("WebKit.WebContent"), graphics: largest("WebKit.GPU"), app: footprint(root) };
}

const COUNT_LISTENERS = `async () => {
  const counts = (window.__listeners = { window: 0, document: 0 });
  for (const [name, target] of [["window", window], ["document", document]]) {
    const live = new Map();
    const add = target.addEventListener.bind(target);
    const remove = target.removeEventListener.bind(target);
    const key = (type, options) => type + String(typeof options === "boolean" ? options : Boolean(options?.capture));
    target.addEventListener = (type, listener, options) => {
      const set = live.get(key(type, options)) ?? new Set();
      live.set(key(type, options), set);
      if (listener && !set.has(listener)) { set.add(listener); counts[name] += 1; }
      add(type, listener, options);
    };
    target.removeEventListener = (type, listener, options) => {
      if (live.get(key(type, options))?.delete(listener)) counts[name] -= 1;
      remove(type, listener, options);
    };
  }
  return true;
}`;

const SWITCH = `async ({ server, expected }) => {
  const button = server === "local"
    ? [...document.querySelectorAll("button.server-rail-button")].find((item) => !item.closest("[data-server-id]"))
    : document.querySelector('[data-server-id="' + server + '"] button.server-rail-button');
  if (!button) return -2;
  const start = performance.now();
  button.click();
  while (![...document.querySelectorAll("[data-chat-id]")].some((row) => row.textContent.includes(expected))) {
    if (performance.now() - start > 45000) return -1;
    await new Promise((done) => setTimeout(done, 4));
  }
  document.body.offsetHeight;
  return Math.round(performance.now() - start);
}`;

const OPEN_CHAT = `async (index) => {
  const rows = [...document.querySelectorAll("[data-chat-id]")];
  const row = rows[index % Math.max(rows.length, 1)];
  (row?.querySelector("button") ?? row)?.click();
  return rows.length;
}`;

const PRESS = `async (label) => {
  const found = [...document.querySelectorAll("button, [role=button], [role=menuitem]")].find((item) => !item.disabled && (item.getAttribute("aria-label") === label || item.innerText.trim() === label));
  found?.click();
  return Boolean(found);
}`;

interface PageCounts {
  dom: number;
  listeners: number;
  animations: number;
  sessions: number;
}

const COUNTS = `async () => ({
  dom: document.getElementsByTagName("*").length,
  listeners: window.__listeners.window + window.__listeners.document,
  animations: document.getAnimations().length,
  sessions: (await window.codebot.remoteDesktop.list()).length,
})`;

async function createAgents(app: AppHandle, prefix: string, count: number): Promise<string[]> {
  const ids: string[] = [];
  for (let index = 0; index < count; index += 1) {
    ids.push(
      await app.call<string>(
        `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
        `${prefix} ${index + 1}`,
      ),
    );
  }
  return ids;
}

const send = (app: AppHandle, agentId: string) =>
  app
    .call(
      `async (agentId) => { await window.codebot.agent.sendMessage({ agentId, text: "[claude soak] work", clientMessageId: crypto.randomUUID() }); return true; }`,
      agentId,
    )
    .catch((error) => say(`send: ${String(error).slice(0, 200)}`));

const middle = (values: number[]) => values.toSorted((left, right) => left - right)[values.length >> 1] ?? 0;
const worst = (values: number[]) => (values.some((value) => value < 0) ? -1 : Math.max(0, ...values));

try {
  await waitForTurn(2);
  await world.start();
  await claim(async () => {
    await world.startHost();
    return world.host;
  });
  const hostAgents = await createAgents(world.host, "Host", AGENTS);
  for (let round = 0; round < FILL_ROUNDS; round += 1) {
    for (const agentId of hostAgents) await send(world.host, agentId);
    await sleep(8_000);
  }
  const client = await claim(() => world.startClientApp());
  await world.signInApp(client, world.owner, false);
  await createAgents(client, "Own", 4);
  const servers = await until(
    "the joined computer is online",
    () => client.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind === "remote" && item.state === "online"),
  );
  const joined = servers.find((item) => item.kind === "remote")?.id ?? "";
  await client.call(
    `async () => { localStorage.setItem("codebot:server-view", "rail"); setTimeout(() => location.reload(), 100); return true; }`,
  );
  await sleep(3_000);
  await until(
    "the server rail shows",
    () =>
      client.call<number>(`async () => document.querySelectorAll("button.server-rail-button").length`).catch(() => 0),
    (count) => count >= 2,
    60_000,
  );
  await sleep(3_000);
  await client.call(COUNT_LISTENERS);
  const toHost = () => client.call<number>(SWITCH, { server: joined, expected: "Host " });
  const toOwn = () => client.call<number>(SWITCH, { server: "local", expected: "Own " });
  const sample = async (label: string) => {
    await sleep(6_000);
    const found = { ...memory(client), ...(await client.call<PageCounts>(COUNTS)) };
    say(JSON.stringify({ label, client: found, host: memory(world.host) }));
    return found;
  };

  const to: Record<"host" | "own", number[]> = { host: [], own: [] };
  for (let index = 0; index < 10; index += 1) {
    await toHost();
    await client.call(OPEN_CHAT, index);
    await toOwn();
  }
  const start = await sample("after 20 switches");
  let last = start;
  for (let index = 1; index <= SWITCHES / 2; index += 1) {
    if (index % 10 === 1) for (const agentId of hostAgents) await send(world.host, agentId);
    to.host.push(await toHost());
    await client.call(OPEN_CHAT, index);
    await sleep(500);
    to.own.push(await toOwn());
    await client.call(OPEN_CHAT, index);
    await sleep(300);
    if (index % 5 === 0) last = await sample(`after ${index * 2 + 20} switches`);
  }
  say(
    JSON.stringify({
      toHostMs: { middle: middle(to.host), worst: worst(to.host) },
      toOwnMs: { middle: middle(to.own), worst: worst(to.own) },
    }),
  );
  check("switches do not raise the window memory", last.window - start.window < GROWTH_LIMIT_MB, [
    start.window,
    last.window,
  ]);
  check("switches do not raise the listeners", last.listeners - start.listeners < 30, [
    start.listeners,
    last.listeners,
  ]);
  check("switches do not raise the elements", last.dom - start.dom < 400, [start.dom, last.dom]);

  await toHost();
  world.host.freeze(true);
  const frozen = await toOwn();
  world.host.freeze(false);
  check("this computer opens at once while the other one is frozen", frozen >= 0 && frozen < SWITCH_LIMIT_MS, frozen);
  await sleep(5_000);

  await toHost();
  const press = (label: string) =>
    until(`press ${label}`, () => client.call<boolean>(PRESS, label), Boolean, 30_000).catch(async (error) => {
      say(
        await client.call<string>(
          `async () => JSON.stringify([...document.querySelectorAll("button, [role=menuitem]")].map((item) => (item.getAttribute("aria-label") || item.innerText.trim()) + (item.disabled ? " (off)" : "")).filter(Boolean))`,
        ),
      );
      throw error;
    });
  const openDesktop = async () => {
    await press("My computers");
    await press("Remote desktop");
  };
  const viewer = () =>
    client.call<boolean>(`async () => document.querySelector("iframe.remote-desktop-viewer") !== null`);
  await openDesktop();
  await until("the remote desktop shows", viewer, Boolean, 60_000);
  const opened = await sample("remote desktop opened");
  await sleep(DESKTOP_SECONDS * 1_000);
  const watched = await sample(`remote desktop after ${DESKTOP_SECONDS} s`);
  check("the remote desktop does not raise the graphics memory", watched.graphics - opened.graphics < GROWTH_LIMIT_MB, [
    opened.graphics,
    watched.graphics,
  ]);
  world.host.freeze(true);
  const fromDesktop = await toOwn();
  world.host.freeze(false);
  check(
    "this computer opens at once from the remote desktop of a frozen computer",
    fromDesktop >= 0 && fromDesktop < SWITCH_LIMIT_MS,
    fromDesktop,
  );
  await sleep(8_000);

  await toHost();
  await until(
    "the host is online again",
    () => client.call<Array<{ id: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.id === joined && item.state === "online"),
    90_000,
  );
  world.host.freeze(true);
  await openDesktop();
  await sleep(1_000);
  const fromConnecting = await toOwn();
  world.host.freeze(false);
  check(
    "this computer opens at once while the remote desktop of a frozen computer connects",
    fromConnecting >= 0 && fromConnecting < SWITCH_LIMIT_MS,
    fromConnecting,
  );
  await sleep(10_000);
  const end = await sample("end");
  check("no remote desktop session stays open", end.sessions === 0, end.sessions);
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  process.exitCode = 1;
} finally {
  world.host?.freeze(false);
  await world.stop();
}
if (failures.length) process.exitCode = 1;
process.exit();
