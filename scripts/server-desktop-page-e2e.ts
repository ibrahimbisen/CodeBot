import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const PERMISSIONS = "Screen Recording";
const ACCESS = "Who can control this computer";
const LOCKED = "Allow access when this computer is locked";
const SHARED = "Allow remote desktop on this computer";
const BEFORE_SIGN_IN = "Allow access before sign-in";
const NOT_OFFERED = "This computer does not offer remote desktop.";
const UPDATE = "Update CodeBot on the host to use remote control.";

interface DesktopPage {
  shows: string[];
  hides: string[];
  /** The switch that must be on before the page offers access before sign-in. */
  first?: string;
}

const pages: Record<string, DesktopPage> = {
  "remote-desktop-on-mac": {
    shows: [PERMISSIONS, "Show CodeBot in Finder", ACCESS, LOCKED, BEFORE_SIGN_IN],
    hides: [NOT_OFFERED, SHARED],
  },
  "remote-desktop-on-windows": {
    shows: [ACCESS, LOCKED, "of this PC"],
    hides: [PERMISSIONS, NOT_OFFERED, SHARED],
    first: LOCKED,
  },
  "remote-desktop-on-linux": { shows: [ACCESS, SHARED], hides: [PERMISSIONS, NOT_OFFERED, LOCKED], first: SHARED },
  "remote-desktop-of-server": { shows: [PERMISSIONS, "go to that Mac"], hides: [ACCESS, NOT_OFFERED, UPDATE] },
  "remote-desktop-of-older-server": { shows: [UPDATE], hides: [PERMISSIONS, NOT_OFFERED] },
  "remote-desktop-not-offered": { shows: [NOT_OFFERED], hides: [PERMISSIONS, UPDATE] },
};

const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 1100 } });
  for (const [story, { shows, hides, first }] of Object.entries(pages)) {
    await page.goto(`${storybook}/iframe.html?id=settings-serversettingsmodal--${story}&viewMode=story`);
    const panel = page.locator('.server-settings-panel[data-tab="desktop"]');
    await panel.waitFor({ timeout: 30_000 });
    for (const text of shows) await panel.getByText(text).first().waitFor({ timeout: 10_000 });
    const seen = await panel.innerText();
    for (const text of hides) assert.ok(!seen.includes(text), `${story} does not show "${text}".`);
    assert.doesNotMatch(seen, /sunshine|moonlight/iu, `${story} names only parts that this app has.`);
    for (const name of [LOCKED, SHARED, BEFORE_SIGN_IN]) {
      const field = panel.getByRole("switch", { name });
      if (await field.count()) assert.equal(await field.isChecked(), false, `${story}: "${name}" is off.`);
    }
    if (!first) continue;
    assert.ok(!seen.includes(BEFORE_SIGN_IN), `${story} offers access before sign-in only after "${first}".`);
    const access = panel.getByRole("switch", { name: first });
    const before = panel.getByRole("switch", { name: BEFORE_SIGN_IN });
    await access.press("Space");
    await before.waitFor({ timeout: 10_000 });
    assert.equal(await before.isChecked(), false, `${story}: access before sign-in stays off.`);
    await before.press("Space");
    await access.press("Space");
    await before.waitFor({ state: "detached", timeout: 10_000 });
  }
} finally {
  await browser.close();
}
