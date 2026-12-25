import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const PERMISSIONS = "Screen Recording";
const ACCESS = "Who can control this computer";
const LOCKED = "Allow access when this computer is locked";
const NOT_OFFERED = "This computer does not offer remote desktop.";
const UPDATE = "Update CodeBot on the host to use remote control.";

const pages = {
  "remote-desktop-on-mac": { shows: [PERMISSIONS, "Show CodeBot in Finder", ACCESS, LOCKED], hides: [NOT_OFFERED] },
  "remote-desktop-on-windows": { shows: [ACCESS, LOCKED, "of this PC"], hides: [PERMISSIONS, NOT_OFFERED] },
  "remote-desktop-of-server": { shows: [PERMISSIONS, "go to that Mac"], hides: [ACCESS, NOT_OFFERED, UPDATE] },
  "remote-desktop-of-older-server": { shows: [UPDATE], hides: [PERMISSIONS, NOT_OFFERED] },
  "remote-desktop-not-offered": { shows: [NOT_OFFERED], hides: [PERMISSIONS, UPDATE] },
};

const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 1100 } });
  for (const [story, { shows, hides }] of Object.entries(pages)) {
    await page.goto(`${storybook}/iframe.html?id=settings-serversettingsmodal--${story}&viewMode=story`);
    const panel = page.locator('.server-settings-panel[data-tab="desktop"]');
    await panel.waitFor({ timeout: 30_000 });
    for (const text of shows) await panel.getByText(text).first().waitFor({ timeout: 10_000 });
    const seen = await panel.innerText();
    for (const text of hides) assert.ok(!seen.includes(text), `${story} does not show "${text}".`);
    assert.doesNotMatch(seen, /sunshine|moonlight/iu, `${story} names only parts that this app has.`);
  }
} finally {
  await browser.close();
}
