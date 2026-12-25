import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 900, height: 700 } });
  await page.goto(`${storybook}/iframe.html?id=foundations-toast--same-error&viewMode=story`);
  const same = page.getByRole("button", { name: "Three equal errors", exact: true });
  const messages = page.locator("[data-sonner-toast]");
  const count = async (wanted: number, when: string) => {
    await page.waitForTimeout(700);
    assert.equal(await messages.count(), wanted, when);
  };

  await same.click();
  await count(1, "Three equal errors at one moment make one message.");
  await page.waitForTimeout(700);
  await same.click();
  await count(1, "The same error again takes the place of the first message.");
  await page.getByRole("button", { name: "Another error", exact: true }).click();
  await count(2, "Another error gets its own message.");

  await page.reload();
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  for (let turn = 0; turn < 4; turn += 1) {
    await same.click();
    await page.waitForTimeout(1_100);
  }
  await count(1, "The same error in a window that nobody sees does not pile up.");
} finally {
  await browser.close();
}
