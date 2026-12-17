import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { en } from "@codebot/i18n";
import { chromium, type Locator, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/server-stack-view-e2e");
const WAIT_MS = 15_000;
const REMOTE_ONLY_AGENT = "Oh My Pi helper";
const VIEW_KEY = "codebot:server-view";

function option(name: string): string | undefined {
  return process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
}
const storybook = option("storybook")?.replace(/\/$/, "");
const browserExecutable = option("browser-executable");
const LOAD_MS = Number(option("load-timeout-ms") ?? 300_000);
assert.ok(storybook, "Pass --storybook=<url> from `bun run storybook`.");

const checks: { name: string; passed: boolean; detail?: unknown }[] = [];
function check(name: string, passed: boolean, detail?: unknown) {
  checks.push({ name, passed, ...(detail === undefined ? {} : { detail }) });
}
const report: { passed: boolean; checks: typeof checks; errors: string[]; error?: string } = {
  passed: false,
  checks,
  errors: [],
};

const rail = (page: Page) => page.getByRole("navigation", { name: en["app.rail.label"], exact: true });
const stack = (page: Page) => rail(page).getByRole("group", { name: en["server.rail.label"], exact: true });
const serverRail = (page: Page) => page.getByRole("complementary", { name: en["server.rail.label"], exact: true });
const servers = (page: Page) => stack(page).locator("button[aria-pressed]");
const serverButton = (page: Page, name: string) =>
  stack(page).getByRole("button", {
    name: new RegExp(`^${en["server.rail.buttonLabel"].replace("{name}", name)}(,|$)`),
  });
const settings = (page: Page) => rail(page).getByRole("button", { name: new RegExp(`^${en["app.rail.settings"]}`) });

async function open(page: Page, story: string): Promise<void> {
  await page.goto(`${storybook}/iframe.html?id=${story}&viewMode=story`, { timeout: LOAD_MS, waitUntil: "commit" });
  await settings(page).waitFor({ timeout: LOAD_MS });
}

async function settled(page: Page, name: string, state: () => Promise<boolean>): Promise<void> {
  const deadline = Date.now() + WAIT_MS;
  let passed = await state();
  while (!passed && Date.now() < deadline) {
    await page.evaluate(() => new Promise(requestAnimationFrame));
    passed = await state();
  }
  check(name, passed);
}

async function chooseLayout(page: Page, name: string): Promise<void> {
  await page.getByRole("menuitem", { name: new RegExp(`^${en["server.menu.layout"]}`) }).click();
  await page.getByRole("menuitemradio", { name, exact: true }).click();
}

const serverNames = (page: Page) =>
  servers(page).evaluateAll((buttons) => buttons.map((button) => button.getAttribute("aria-label") ?? ""));

async function inWindow(page: Page, button: Locator): Promise<boolean> {
  const box = await button.boundingBox();
  const size = page.viewportSize();
  return !!box && !!size && box.y >= 0 && box.y + box.height <= size.height;
}

async function shot(page: Page, name: string): Promise<void> {
  await page.waitForFunction(
    () =>
      [...document.images].every((image) => image.complete) &&
      document
        .getAnimations()
        .every(
          (animation) => animation.effect?.getTiming().iterations === Infinity || animation.playState !== "running",
        ),
    undefined,
    { timeout: WAIT_MS },
  );
  await page.screenshot({ path: join(OUT, `${name}.png`) });
}

interface DragReport {
  before: string[];
  after: string[];
  events: string;
  sameList: boolean;
}

async function drag(page: Page, list: Locator, name: string, target: string): Promise<DragReport> {
  const button = (label: string) =>
    list.getByRole("button", { name: new RegExp(`^${en["server.rail.buttonLabel"].replace("{name}", label)}(,|$)`) });
  const names = () =>
    list
      .locator("button[aria-pressed]")
      .evaluateAll((buttons) => buttons.map((item) => item.getAttribute("aria-label") ?? ""));
  await button(name).hover();
  const before = await names();
  const goal = before.findIndex((label) => label.startsWith(target));
  const listBefore = await list.elementHandle();
  await page.evaluate(() => {
    document.documentElement.dataset.e2eDragEvents = "";
    for (const type of ["dragstart", "drop", "dragend"])
      window.addEventListener(
        type,
        () => {
          document.documentElement.dataset.e2eDragEvents += `${type} `;
        },
        { capture: true },
      );
  });
  const end = await button(target).boundingBox();
  assert.ok(end);
  await page.mouse.down();
  await page.mouse.move(end.x + end.width / 2, end.y + end.height / 2, { steps: 12 });
  await page.mouse.up();
  const deadline = Date.now() + WAIT_MS;
  while (!(await names())[goal]?.startsWith(name) && Date.now() < deadline)
    await page.evaluate(() => new Promise(requestAnimationFrame));
  const events = await page.evaluate(() => document.documentElement.dataset.e2eDragEvents ?? "");
  const sameList = (await listBefore?.evaluate((element) => element.isConnected)) ?? false;
  return { before, after: await names(), events, sameList };
}

async function checkDrag(page: Page, label: string, list: Locator, name: string, target: string): Promise<void> {
  const result = await drag(page, list, name, target);
  const goal = result.before.findIndex((entry) => entry.startsWith(target));
  check(label, goal >= 0 && result.after[goal]?.startsWith(name) === true, result);
}

async function checkReach(page: Page, size: string): Promise<void> {
  await settled(page, `${size}: Settings stays in the window`, () => inWindow(page, settings(page)));
  const help = rail(page).getByRole("button", { name: en["app.help.label"], exact: true });
  check(`${size}: Help stays in the window`, (await inWindow(page, help)) && (await hitByPointer(help)));
  await page.waitForFunction(
    (selector) =>
      new Promise<boolean>((done) => {
        const count = document.querySelectorAll(selector).length;
        requestAnimationFrame(() =>
          requestAnimationFrame(() =>
            requestAnimationFrame(() => done(document.querySelectorAll(selector).length === count)),
          ),
        );
      }),
    ".window-rail button",
    { timeout: WAIT_MS },
  );
  const unreachable: string[] = [];
  for (const button of await rail(page).locator("button").all()) {
    await button.scrollIntoViewIfNeeded();
    if (!(await inWindow(page, button)) || !(await hitByPointer(button)))
      unreachable.push((await button.getAttribute("aria-label")) ?? "");
  }
  check(`${size}: each button is reachable`, unreachable.length === 0, unreachable);
  await servers(page).first().scrollIntoViewIfNeeded();
}

async function hitByPointer(button: Locator): Promise<boolean> {
  return button.evaluate((element) => {
    const box = element.getBoundingClientRect();
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
    return hit !== null && element.contains(hit);
  });
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch(
  browserExecutable ? { executablePath: browserExecutable } : { channel: "chrome" },
);
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.on("pageerror", (error) => report.errors.push(error.stack ?? String(error)));

  await open(page, "app--playground");
  await rail(page)
    .getByRole("button", { name: new RegExp(`^${en["server.menu.open"].split("{name}")[0]}`) })
    .click();
  await chooseLayout(page, en["server.menu.layoutStack"]);
  await stack(page).waitFor({ timeout: WAIT_MS });
  check("the choice is saved", (await page.evaluate((key) => localStorage.getItem(key), VIEW_KEY)) === "stack");
  check("no second column", (await serverRail(page).count()) === 0);
  const names = await serverNames(page);
  check("every server shows", names.length === 3, names);
  const settingsBox = await settings(page).boundingBox();
  const boxes = await servers(page).evaluateAll((buttons) =>
    buttons.map((button) => button.getBoundingClientRect().toJSON()),
  );
  const addBox = await stack(page).getByRole("button", { name: en["server.rail.add"], exact: true }).boundingBox();
  const tops = [settingsBox?.y ?? Number.NaN, ...boxes.map((box) => box.y), addBox?.y ?? Number.NaN];
  check(
    "Settings, the servers and Add stand one below the other in one column",
    tops.every((top, index) => index === 0 || top > (tops[index - 1] ?? Number.NaN)) &&
      boxes.every((box) => Math.abs(box.x - (settingsBox?.x ?? Number.NaN)) < 1),
    tops,
  );
  await shot(page, "three-servers");

  await serverButton(page, "CodeBot team").focus();
  await page.keyboard.press("Alt+ArrowDown");
  await settled(page, "Alt+ArrowDown moves the server", async () =>
    Boolean((await serverNames(page))[2]?.startsWith("CodeBot team")),
  );
  await checkDrag(page, "a drag moves the server", stack(page), "CodeBot team", "Research server");

  await serverButton(page, "CodeBot team").hover();
  const tip = page.getByRole("tooltip").filter({ hasText: "CodeBot team" });
  await tip.waitFor({ timeout: WAIT_MS });
  check("the tooltip has the name", true);
  await serverButton(page, "CodeBot team").click();
  await settled(
    page,
    "a click switches the server",
    async () => (await serverButton(page, "CodeBot team").getAttribute("aria-pressed")) === "true",
  );
  check("one server is current", (await stack(page).locator("button[aria-pressed=true]").count()) === 1);

  await page.getByText(REMOTE_ONLY_AGENT, { exact: true }).first().waitFor({ timeout: WAIT_MS });
  await settled(page, "the new server takes the pointer", () => hitByPointer(serverButton(page, "CodeBot team")));
  await checkDrag(
    page,
    "a drag moves the current server after a switch",
    stack(page),
    "CodeBot team",
    "Research server",
  );

  await serverButton(page, "CodeBot team").click({ button: "right" });
  await page.getByRole("menu").first().waitFor({ timeout: WAIT_MS });
  check("a right-click opens one menu", (await page.getByRole("menu").count()) === 1);
  check(
    "the menu has the server actions",
    (await page.getByRole("menuitem", { name: en["server.rail.settings"], exact: true }).count()) === 1,
  );
  await page.getByRole("menuitem", { name: new RegExp(`^${en["server.menu.layout"]}`) }).click();
  await page.getByRole("menuitemradio", { name: en["server.menu.layoutStack"], exact: true }).waitFor();
  await shot(page, "server-menu");
  await page.getByRole("menuitemradio", { name: en["server.menu.layoutRail"], exact: true }).click();
  await serverRail(page).waitFor({ timeout: WAIT_MS });
  check("the rail comes back", (await stack(page).count()) === 0);
  await checkDrag(
    page,
    "a drag moves the current server in the rail",
    serverRail(page),
    "CodeBot team",
    "Research server",
  );

  await open(page, "app--server-stack-one-server");
  await servers(page).first().waitFor();
  check("one server shows", (await servers(page).count()) === 1);
  await shot(page, "one-server");

  await open(page, "app--server-stack-many-servers");
  await servers(page).first().waitFor();
  await shot(page, "twelve-servers");
  for (const [width, height] of [
    [1280, 1000],
    [1280, 800],
    [960, 640],
  ] as const) {
    await page.setViewportSize({ width, height });
    const size = `${width}x${height}`;
    await checkReach(page, size);
    await shot(page, `twelve-servers-${size}`);
  }
  const last = serverButton(page, "Team 11");
  await last.scrollIntoViewIfNeeded();
  await last.click();
  await settled(
    page,
    "the last server becomes current and stays visible",
    async () => (await last.getAttribute("aria-pressed")) === "true" && (await hitByPointer(last)),
  );
  await shot(page, "low-window-last-server");

  await open(page, "window-pagerail--server-stack-many-accounts");
  await servers(page).first().waitFor();
  for (const height of [1000, 640]) {
    await page.setViewportSize({ width: 960, height });
    await checkReach(page, `many accounts, ${height} px high`);
    await shot(page, `many-accounts-${height}`);
  }

  report.passed = checks.every((entry) => entry.passed) && report.errors.length === 0;
} catch (error) {
  report.error = error instanceof Error ? (error.stack ?? error.message) : String(error);
  for (const context of browser.contexts())
    for (const [index, page] of context.pages().entries())
      await page.screenshot({ path: join(OUT, `failed-${index}.png`) }).catch(() => undefined);
} finally {
  await browser.close();
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
}
process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
process.exit(report.passed ? 0 : 1);
