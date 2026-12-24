import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { chromium, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/side-panel-joined-server-e2e");
const WAIT_MS = 20_000;
const EXPLORER_OPTIONS = ["Open Explorer", "Open Changes & Git"];
const CASES = [
  { story: "app--joined-server-owner", name: "an owner", shown: true },
  { story: "app--joined-server-admin", name: "an admin", shown: true },
  { story: "app--joined-server-member", name: "a member", shown: false },
  { story: "app--joined-server-without-explorer", name: "an owner of a server without explorer-v1", shown: false },
] as const;

function option(name: string): string | undefined {
  return process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
}
const storybook = option("storybook")?.replace(/\/$/, "");
const browserExecutable = option("browser-executable");
assert.ok(storybook, "Pass --storybook=<url> from `bun run storybook`.");

const checks: { name: string; passed: boolean; detail?: unknown }[] = [];
const report: { passed: boolean; checks: typeof checks; errors: string[] } = { passed: false, checks, errors: [] };
function check(name: string, passed: boolean, detail: unknown): void {
  checks.push({ name, passed, detail });
  process.stdout.write(`${passed ? "PASS" : "FAIL"} ${name}\n`);
}

async function launcherOptions(page: Page, story: string): Promise<string[]> {
  await page.goto(`${storybook}/iframe.html?id=${story}&viewMode=story`, {
    timeout: 120_000,
    waitUntil: "domcontentloaded",
  });
  const toggle = page.locator(".side-panel-toggle");
  await toggle.waitFor({ timeout: 120_000 });
  await toggle.click();
  await page.getByRole("button", { name: "Open Files", exact: true }).waitFor({ timeout: WAIT_MS });
  return (await page.locator(".side-panel-launch").allInnerTexts()).map((text) => text.trim());
}

async function checkPanes(page: Page): Promise<void> {
  await page.getByRole("button", { name: "Open Explorer", exact: true }).click();
  const tree = page.locator("#explorer-panel").getByRole("tree", { name: "File tree" });
  const file = tree.getByRole("treeitem", { name: /^\.gitignore/u });
  await file.waitFor({ timeout: WAIT_MS });
  await file.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Copy path", exact: true }).waitFor({ timeout: WAIT_MS });
  const items = (await page.getByRole("menuitem").allInnerTexts()).map((text) => text.trim());
  check(
    "the file menu of a joined server has no item that opens a folder of this computer",
    items.length > 0 && !items.some((item) => /show in|reveal/iu.test(item)),
    items,
  );
  await page.keyboard.press("Escape");
}

async function checkFoldersNotLoaded(page: Page): Promise<void> {
  await page.goto(`${storybook}/iframe.html?id=explorer-changesandgit--folders-not-loaded&viewMode=story`);
  const panel = page.locator(".explorer-git-body").filter({ hasText: "The selected server is offline." });
  const shown = await panel.waitFor({ timeout: WAIT_MS }).then(
    () => true,
    () => false,
  );
  check("Changes & Git says why the folders of a server did not load", shown, await page.locator("body").innerText());
  await page.screenshot({ path: join(OUT, "folders-not-loaded.png") });
  if (!shown) return;
  await page.locator('[data-server="offline"]').evaluate((frame) => frame.setAttribute("data-server", "online"));
  await panel.getByRole("button", { name: "Retry", exact: true }).click();
  const loaded = await page
    .locator(".explorer-graph-row")
    .first()
    .waitFor({ timeout: WAIT_MS })
    .then(
      () => true,
      () => false,
    );
  check("Retry loads Changes & Git", loaded, await page.locator("body").innerText());
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch(
  browserExecutable ? { executablePath: browserExecutable } : { channel: "chrome" },
);
try {
  for (const { story, name, shown } of CASES) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    page.on("pageerror", (error) => report.errors.push(error.stack ?? String(error)));
    const options = await launcherOptions(page, story);
    await page.screenshot({ path: join(OUT, `${story}.png`) });
    check(
      `${name} ${shown ? "gets" : "does not get"} Explorer and Changes & Git on a joined server`,
      EXPLORER_OPTIONS.every((label) => options.includes(label) === shown),
      options,
    );
    if (shown && checks.at(-1)?.passed && story === CASES[0].story) await checkPanes(page);
    await page.close();
  }
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.on("pageerror", (error) => report.errors.push(error.stack ?? String(error)));
  await checkFoldersNotLoaded(page);
  await page.close();
  check("no page errors", report.errors.length === 0, report.errors);
  report.passed = checks.every((entry) => entry.passed);
} catch (error) {
  report.errors.push(error instanceof Error ? (error.stack ?? error.message) : String(error));
} finally {
  await browser.close();
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  for (const error of report.errors) process.stdout.write(`${error}\n`);
  process.stdout.write(`passed: ${report.passed}. Report: ${join(OUT, "report.json")}\n`);
  if (!report.passed) process.exitCode = 1;
}
