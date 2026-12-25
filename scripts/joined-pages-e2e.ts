import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { chromium } from "playwright-core";
import { Checks } from "./account-e2e-support";
import { say, stoppedByPageRule, until } from "./chat-e2e-support";
import { features, pageErrors, runStep, watchPage } from "./joined-features-e2e/run";
import { STEPS } from "./joined-features-e2e/steps";
import { type AppHandle, World, waitForTurn } from "./server-connection-e2e/world";

const CONTENT = [
  "agent: create",
  "agent: the first answer arrives",
  "agent: name, title, colors and settings are saved",
  "chat: attachment",
  "routine: make, change, test and read the runs",
  "group chat: make",
  "group chat: a message gets an answer",
  "project: make with an agent",
  "workflow: make, save and read the versions",
];
const RAIL_PAGES = [
  "workflows",
  "tasks",
  "schedule",
  "usage",
  "library",
  "livePages",
  "browsers",
  "computers",
  "velm",
  "providers",
  "crm",
];
const RAIL = ".window-rail-pages .window-rail-button, .window-rail-end .window-rail-button";
const SECTIONS = ".settings-page-sections .settings-modal-nav-item:not(.settings-page-switch)";
const SKIPPED = /^(?:More|Help|Settings|Open server menu)/u;
const LAUNCHER = ".side-panel-launcher .side-panel-launch";
const TOGGLE = ".side-panel-toggle";
const SETTINGS_ROWS = ".settings-panel .settings-link";
const SETTINGS_BACK = ".settings-panel button:has(.settings-back-icon)";
const EXPORT_TILE = ".instance-transfer-tile";
/** A hidden test app does not set up the remote desktop, and its settings page says so. */
const NO_DESKTOP = "Remote desktop setup is unavailable.";

interface View {
  text: string;
  errors: string[];
  loading: string[];
  tabs: string[];
}

const checks = new Checks();
const { JP_CLIENT_SHELL: clientShell, JP_HOST_SHELL: hostShell } = process.env;
const ownOnly = process.env.JP_OWN_ONLY === "1";
const joinedOnly = process.env.JP_JOINED_ONLY === "1";
const second = process.env.JP_SECOND === "1";
const role = process.env.JP_ROLE === "admin" || process.env.JP_ROLE === "member" ? process.env.JP_ROLE : "owner";
const level = process.env.JP_LEVEL ?? "chat";
const world: World = new World({
  ...(clientShell ? { clientShell } : {}),
  ...(hostShell ? { hostShell } : {}),
  noSignal: ownOnly,
  appEnvironment: (name) => ({
    CODEBOT_SHELL_TEST_SAVE_DIR: join(world.runDir, name, "saved"),
    CODEBOT_CHROME_PATH: process.env.CODEBOT_CHROME_PATH ?? chromium.executablePath(),
    CODEBOT_BROWSER_SYSTEM: "0",
  }),
});

const LOOK = `async ({ root }) => {
  const started = Date.now();
  const seen = (element) => element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && element.getBoundingClientRect().width > 0;
  const area = () => [...document.querySelectorAll(root)].find(seen) ?? document.body;
  const busy = () =>
    [...area().querySelectorAll('.ui-spinner, .ui-skeleton, [aria-busy="true"], [class*="skeleton"], [class*="-loading"], [class*="spinner"]')]
      .filter(seen)
      .map((element) => String(element.getAttribute("class") ?? element.tagName));
  let text = "";
  let since = Date.now();
  while (Date.now() - since < 700 && Date.now() - started < 15000) {
    const now = area().innerText;
    if (now !== text || busy().length > 0) {
      text = now;
      since = Date.now();
    }
    await new Promise((done) => setTimeout(done, 100));
  }
  const errors = [...document.querySelectorAll('[role="alert"], [class*="error"], .ui-toast')]
    .filter((element) => seen(element) && element.innerText?.trim())
    .map((element) => element.innerText.trim().replaceAll("\\n", " | ").slice(0, 300));
  const tabs = [...area().querySelectorAll('[role="tab"]')]
    .filter((tab) => seen(tab) && !tab.closest(".side-panel-header"))
    .map((tab) => tab.innerText.trim() || tab.getAttribute("aria-label") || "");
  return { text: area().innerText, errors: [...new Set(errors)], loading: [...new Set(busy())], tabs };
}`;

const LEAVE = `async (server) => {
  const wait = async (find) => {
    for (let turn = 0; turn < 80; turn += 1) {
      const found = await find();
      if (found) return found;
      await new Promise((done) => setTimeout(done, 250));
    }
    return null;
  };
  const named = (selector, text) =>
    [...document.querySelectorAll(selector)].find((item) => item.checkVisibility() && item.innerText.trim() === text);
  const menu = document.querySelector(".window-rail-server");
  const { right, top } = menu.getBoundingClientRect();
  menu.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: right, clientY: top }));
  const item = await wait(() => named("[role=menuitem]", "Leave server"));
  if (!item) return "The menu of the server has no Leave server.";
  const pointer = { bubbles: true, cancelable: true, button: 0, pointerType: "mouse" };
  item.dispatchEvent(new PointerEvent("pointerdown", pointer));
  item.dispatchEvent(new PointerEvent("pointerup", pointer));
  item.click();
  const button = await wait(() => named("[role=alertdialog] button, [role=dialog] button", "Leave server"));
  if (!button) return "The app does not ask.";
  button.click();
  const gone = await wait(async () => !(await window.codebot.servers.list()).some(({ id }) => id === server));
  return gone ? "" : "Still in the list: " + (document.querySelector("[role=alertdialog], [role=dialog]")?.innerText ?? "");
}`;

const labels = (app: AppHandle, selector: string) =>
  app.call<string[]>(
    `async (selector) => [...document.querySelectorAll(selector)]
      .filter((element) => element.checkVisibility())
      .map((element) => element.getAttribute("aria-label") || element.innerText.trim().split("\\n")[0])`,
    selector,
  );

const press = (app: AppHandle, selector: string, label: string) =>
  app.call<boolean>(
    `async ({ selector, label }) => {
      const found = [...document.querySelectorAll(selector)].find(
        (element) => element.checkVisibility() && (element.getAttribute("aria-label") || element.innerText.trim()).startsWith(label),
      );
      found?.click();
      return Boolean(found);
    }`,
    { selector, label },
  );

const pressTab = (app: AppHandle, root: string, label: string) =>
  app.call<boolean>(
    `async ({ root, label }) => {
      const tabs = [...document.querySelectorAll(root)].flatMap((area) => [...area.querySelectorAll('[role="tab"]')]);
      const found = tabs.find((tab) => tab.checkVisibility() && (tab.innerText.trim() || tab.getAttribute("aria-label")) === label);
      found?.click();
      return Boolean(found);
    }`,
    { root, label },
  );

async function crawl(app: AppHandle, place: string): Promise<Map<string, View>> {
  const views = new Map<string, View>();
  let picture = 0;
  let before: string[] = [];
  const look = async (name: string, root = "body", withTabs = true): Promise<void> => {
    const view = await app.call<View>(LOOK, { root });
    const uncaught = (await pageErrors(app)).filter((error) => !error.startsWith("ResizeObserver loop"));
    const shown = view.errors.filter((error) => error !== NO_DESKTOP);
    view.errors = shown.filter((error) => !before.includes(error));
    before = shown;
    view.errors.push(...uncaught.map((error) => `uncaught: ${error}`));
    views.set(name, view);
    picture += 1;
    const file = `${place}-${String(picture).padStart(3, "0")}`;
    await app
      .call(`async (name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`, file)
      .catch(() => undefined);
    say(
      `  ${place} ${file} ${name}: ${view.text.length} letters${view.loading.length > 0 ? `, LOADING ${view.loading.join(" ")}` : ""}${view.errors.length > 0 ? `, ERRORS ${view.errors.join(" || ")}` : ""}`,
    );
    if (!withTabs || view.tabs.length < 2) return;
    for (const tab of view.tabs.slice(0, 12))
      if (tab && (await pressTab(app, root, tab))) await look(`${name} > ${tab}`, root, false);
  };

  await app.call(
    `async (pages) => {
      localStorage.setItem("codebot:rail-pins", JSON.stringify(Object.fromEntries(pages.map((page) => [page, true]))));
      window.dispatchEvent(new StorageEvent("storage", { key: null }));
      await new Promise((done) => setTimeout(done, 500));
    }`,
    RAIL_PAGES,
  );
  for (const label of (await labels(app, RAIL)).filter((name) => !SKIPPED.test(name))) {
    if (!(await press(app, RAIL, label))) continue;
    await app.call(`async () => new Promise((done) => setTimeout(done, 300))`);
    const sections = await labels(app, SECTIONS);
    await look(`page ${label.replaceAll(/\d+/gu, "N")}`, "body", sections.length === 0);
    for (const section of sections)
      if (await press(app, SECTIONS, section)) {
        const name = `page ${label} / ${section}`;
        await look(name, ".settings-page-content");
        if (section === "Transfer" && (await press(app, EXPORT_TILE, "")))
          await look(`${name} / Export`, ".settings-page-content", false);
      }
  }
  for (const chat of ["Nova", "Trip"]) {
    await press(app, RAIL, (await labels(app, RAIL))[0] ?? "");
    await pressTab(app, "body", "All");
    const opened = await app.call<boolean>(
      `async (name) => {
        const row = [...document.querySelectorAll(".agent-row")].find((item) => item.innerText.includes(name));
        row?.click();
        return Boolean(row);
      }`,
      chat,
    );
    if (!opened) {
      say(`  ${place} no row of ${chat}`);
      continue;
    }
    await look(`chat ${chat}`, "body", false);
    await openLauncher(app);
    for (const pane of await labels(app, LAUNCHER)) {
      await openLauncher(app);
      if (!(await press(app, LAUNCHER, pane))) continue;
      await look(`chat ${chat} / ${pane}`, ".browser-panel, .settings-panel");
      for (const row of await labels(app, SETTINGS_ROWS)) {
        if (!(await press(app, SETTINGS_ROWS, row))) continue;
        await look(`chat ${chat} / ${pane} / ${row}`, ".settings-panel");
        await press(app, SETTINGS_BACK, "");
        await look(`chat ${chat} / ${pane} again`, ".settings-panel", false);
      }
      await app.call(
        `async () => {
          document.querySelector(".side-panel-tab[data-selected] .side-panel-tab-close")?.click();
          await new Promise((done) => setTimeout(done, 400));
        }`,
      );
    }
  }
  return views;
}

async function openLauncher(app: AppHandle): Promise<void> {
  await app.call(
    `async ({ launcher, toggle }) => {
      for (let turn = 0; turn < 4 && !document.querySelector(launcher); turn += 1) {
        document.querySelector(toggle)?.click();
        await new Promise((done) => setTimeout(done, 700));
      }
    }`,
    { launcher: LAUNCHER, toggle: TOGGLE },
  );
}

function lines(view: View): string[] {
  return [
    ...new Set(
      view.text
        .split("\n")
        .map((line) => line.trim().replaceAll(/\d+/gu, "N"))
        .filter(Boolean),
    ),
  ];
}

async function makeContent(app: AppHandle, server: string, home: string): Promise<void> {
  await features(app, server);
  await app.call(`async () => { window.dispatchEvent(new Event("focus")); }`);
  for (const [name, step] of STEPS.filter(([item]) => CONTENT.includes(item))) {
    const answer = await runStep(app, step, server, home);
    if (!answer.ok) say(`  ${server} FAIL ${name}: ${answer.text.slice(0, 300)}`);
  }
}

async function startHost(): Promise<string> {
  await world.startHost();
  const home = join(world.host.dir, "home");
  mkdirSync(join(home, "Plans"), { recursive: true });
  return home;
}

async function shareAgents(app: AppHandle): Promise<void> {
  await app.call(
    `async (level) => {
      const { agent, hostAdmin } = window.codebot;
      const agents = await agent.listAgents("local");
      const { revision, roles } = await hostAdmin.getAgentAccess("local");
      const everyone = Object.fromEntries(agents.map(({ id }) => [id, level]));
      await hostAdmin.setAgentAccess({ revision, everyone, roles: roles ?? [] }, "local");
    }`,
    level,
  );
}

async function joinedServer(app: AppHandle): Promise<string> {
  const servers = await until(
    "the client app lists the host",
    () => app.call<Array<{ id: string; kind: string; state: string }>>(`async () => window.codebot.servers.list()`),
    (items) => items.some((item) => item.kind !== "local" && item.state === "online"),
  );
  return servers.find((item) => item.kind !== "local")?.id ?? "";
}

let passed = false;
try {
  await waitForTurn(1);
  await world.start();
  if (role !== "owner") {
    const hostHome = await startHost();
    await watchPage(world.host);
    await makeContent(world.host, "local", hostHome);
    await shareAgents(world.host);
  }
  const person = role === "owner" ? world.owner : await world.addMember("Bea Member", "bea@example.com", role);
  const client = await world.startClientApp();
  await world.signInApp(client, person, false);
  await watchPage(client);
  let own = new Map<string, View>();
  if (role === "owner" && !joinedOnly) {
    const home = join(client.dir, "workspace");
    mkdirSync(join(home, "Plans"), { recursive: true });
    await makeContent(client, "local", home);
    own = await crawl(client, "own");
  }
  const report: string[] = [];
  const add = (place: string, views: Map<string, View>) => {
    for (const [name, view] of views)
      checks.add(
        `${place}: ${name} opens without an error`,
        view.errors.length === 0 && view.loading.length === 0,
        [...view.errors, ...view.loading].slice(0, 6),
      );
  };
  add("own computer", own);
  if (!ownOnly) {
    const hostHome = second ? join(client.dir, "home") : role === "owner" ? await startHost() : "";
    if (second) mkdirSync(join(hostHome, "Plans"), { recursive: true });
    const server = second ? await world.secondServer(client, "Second studio") : await joinedServer(client);
    await client.call(`async (id) => { await window.codebot.servers.select(id); return true; }`, server);
    if (role === "owner") await makeContent(client, server, hostHome);
    const joined = await crawl(client, role === "owner" ? "joined" : role);
    add(role === "owner" ? "joined computer" : `joined computer as ${role}`, joined);
    if (role !== "owner") {
      const problem = await client.call<string>(LEAVE, server);
      checks.add(`a person with the role ${role} leaves the server with its menu`, problem === "", problem);
      const active = await client.call<string>(
        `async () => (await window.codebot.servers.list()).find((item) => item.active)?.id ?? ""`,
      );
      checks.add("the app goes back to the own computer", active === "local", active);
      const members = await until(
        "the host lists only the people who are still there",
        () =>
          world.host.call<string[]>(
            `async () => (await window.codebot.host.listMembers()).filter((member) => !member.disabled).map((member) => String(member.name))`,
          ),
        (names) => !names.includes(person.name),
        30_000,
      ).catch(() => [person.name]);
      checks.add("at the host the person is not active any more", !members.includes(person.name), members);
      const after = await client.call<View>(LOOK, { root: "body" });
      checks.add("no error shows after the person left", after.errors.length === 0, after.errors);
    }
    for (const name of new Set([...own.keys(), ...joined.keys()])) {
      const [before, after] = [own.get(name), joined.get(name)];
      if (!before || !after) {
        report.push(`## ${name}: only on the ${before ? "own" : "joined"} computer`);
        if (after && (role !== "owner" || joinedOnly)) report.push(...lines(after).map((line) => `  ${line}`));
        continue;
      }
      const [first, second] = [lines(before), lines(after)];
      const gone = first.filter((line) => !second.includes(line));
      const fresh = second.filter((line) => !first.includes(line));
      if (gone.length + fresh.length > 0)
        report.push(
          `## ${name}`,
          ...gone.map((line) => `  own:    ${line}`),
          ...fresh.map((line) => `  joined: ${line}`),
        );
    }
  }
  const file = join(client.dir, "reports", "joined-pages.txt");
  writeFileSync(file, report.join("\n"));
  say(`The differences of the texts are in ${file}`);
  checks.add("the page rule stops nothing on these pages", stoppedByPageRule().length === 0, stoppedByPageRule());
  passed = await checks.writeReport("joined-pages");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await world.stop();
}
say(`RESULT: ${passed ? "PASS" : "FAIL"}`);
process.exit(passed ? 0 : 1);
