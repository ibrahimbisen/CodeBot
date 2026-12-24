import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const stories = [
  "settings-serversettingsmodal--sharing-owner",
  "settings-serversettingsmodal--action-error",
  "conversation-browserfullview--popup-blocked",
  "routines-calendar--load-error",
];

const browser = await chromium.launch();
try {
  for (const width of [1280, 760]) {
    const page = await browser.newPage({ viewport: { width, height: 820 } });
    for (const story of stories) {
      await page.goto(`${storybook}/iframe.html?id=${story}&viewMode=story`);
      const notice = page.locator(".ui-alert", { has: page.locator("button") }).first();
      await notice.waitFor({ timeout: 30_000 });
      const text = await notice.locator(".ui-alert-content, .ui-alert-description").first().boundingBox();
      const button = await notice.locator("button").first().boundingBox();
      const last = await notice.locator("button").last().boundingBox();
      const frame = await notice.boundingBox();
      assert.ok(text && button && last && frame, `${story} shows a notice with a text and a button.`);
      assert.ok(text.x + text.width <= button.x + 1, `${story} at ${width} px: no button covers the text.`);
      const space = frame.x + frame.width - (last.x + last.width);
      assert.ok(space >= 0 && space < 24, `${story} at ${width} px: the button is at the end of the notice.`);
    }
    await page.close();
  }
} finally {
  await browser.close();
}
