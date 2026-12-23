import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/draft-stash-e2e");
const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
if (!storybook) throw new Error("Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const STASH_KEY = "codebot:prompt-stash:v1";
const SHORTCUTS_KEY = "codebot:keyboard-shortcuts";
const SAVE = process.platform === "darwin" ? "Meta+s" : "Control+s";
const HELP = process.platform === "darwin" ? "Meta+/" : "Control+/";
const DRAFT = "keep this draft";
const checks: { name: string; passed: boolean; detail?: string }[] = [];

async function step(name: string, run: () => Promise<void>): Promise<void> {
  try {
    await run();
    checks.push({ name, passed: true });
    process.stdout.write(`ok   ${name}\n`);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    checks.push({ name, passed: false, detail });
    process.stdout.write(`FAIL ${name}: ${detail}\n`);
    throw error;
  }
}

const editor = (page: Page) => page.locator(".composer-editor-surface").first();
const stashButton = (page: Page) => page.getByRole("button", { name: /^Stashed drafts:/ });
const stored = (page: Page, key: string) => page.evaluate((key) => window.localStorage.getItem(key), key);
const editorText = async (page: Page) => (await editor(page).innerText()).trim();

async function pressSave(page: Page): Promise<boolean> {
  await page.evaluate(() => {
    delete document.body.dataset.savePrevented;
    window.addEventListener("keydown", function record(event) {
      if (event.key.toLowerCase() !== "s") return;
      document.body.dataset.savePrevented = String(event.defaultPrevented);
      window.removeEventListener("keydown", record);
    });
  });
  await editor(page).click();
  await page.keyboard.press(SAVE);
  return (await page.evaluate(() => document.body.dataset.savePrevented)) === "true";
}

async function type(page: Page, text: string): Promise<void> {
  await editor(page).click();
  await page.keyboard.press(process.platform === "darwin" ? "Meta+a" : "Control+a");
  await page.keyboard.press("Backspace");
  if (text) await page.keyboard.insertText(text);
}

async function inKeyboardSettings(page: Page, run: (row: ReturnType<Page["locator"]>) => Promise<void>) {
  await page.locator("body").click({ position: { x: 1, y: 1 } });
  await page.keyboard.press(HELP);
  const row = page.locator('[data-settings-row="shortcut.command.stashDraft"]');
  await row.waitFor({ timeout: 30_000 });
  await row.scrollIntoViewIfNeeded();
  await run(row);
  await page.getByRole("button", { name: "Close", exact: true }).first().click();
  await row.waitFor({ state: "detached", timeout: 30_000 });
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch({ args: ["--mute-audio"] });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 860 } });
  await page.goto(`${storybook}/iframe.html?id=app--playground&viewMode=story`, { timeout: 180_000 });
  await page.evaluate(
    ([stash, shortcuts]) => {
      window.localStorage.removeItem(shortcuts);
      window.localStorage.setItem(stash, JSON.stringify(["an old stashed draft"]));
    },
    [STASH_KEY, SHORTCUTS_KEY] as const,
  );
  await page.reload({ timeout: 180_000 });
  await editor(page).waitFor({ timeout: 180_000 });

  await step("off: the save key keeps the text and stops the browser save page", async () => {
    await type(page, DRAFT);
    assert.equal(await pressSave(page), true);
    assert.equal(await editorText(page), DRAFT);
    assert.equal(await stashButton(page).count(), 0);
    assert.equal(await page.getByText("Draft stashed.").count(), 0);
    assert.equal(await stored(page, STASH_KEY), JSON.stringify(["an old stashed draft"]));
  });

  await step("turn on in Settings > Keyboard", async () => {
    await inKeyboardSettings(page, async (row) => {
      await row.screenshot({ path: resolve(OUT, "settings-off.png") });
      await row.getByRole("button", { name: "Change the shortcut for Stash the draft" }).click();
      await page.keyboard.press(SAVE);
      await row.getByRole("button", { name: "Reset", exact: true }).waitFor();
      await row.screenshot({ path: resolve(OUT, "settings-on.png") });
    });
  });

  await step("on: the old draft shows again and the save key stashes", async () => {
    await stashButton(page).waitFor();
    assert.equal(await stashButton(page).innerText(), "Stashed drafts: 1");
    await type(page, DRAFT);
    await pressSave(page);
    await page.getByText("Draft stashed.").first().waitFor();
    assert.equal(await editorText(page), "");
    assert.equal(await stashButton(page).innerText(), "Stashed drafts: 2");
    await page.screenshot({ path: resolve(OUT, "chat-on.png") });
  });

  await step("off again: the button goes away and the drafts stay saved", async () => {
    await inKeyboardSettings(page, async (row) => {
      await row.getByRole("button", { name: "Reset", exact: true }).click();
    });
    assert.equal(await stashButton(page).count(), 0);
    assert.equal(await stored(page, SHORTCUTS_KEY), null);
    assert.equal(await stored(page, STASH_KEY), JSON.stringify(["an old stashed draft", DRAFT]));
  });
} finally {
  await browser.close();
  const passed = checks.length === 4 && checks.every((entry) => entry.passed);
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify({ passed, checks }, null, 2)}\n`);
  if (!passed) process.exitCode = 1;
}
