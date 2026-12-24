import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import type { HostUpdateStatus, ServerSummary } from "@codebot/contracts/ipc";
import { translateFor } from "@codebot/i18n";
import { chromium } from "playwright-core";

declare global {
  interface Window {
    testServerState?: (serverId: string, state: ServerSummary["state"]) => Promise<void>;
    testHostStatus?: Partial<HostUpdateStatus>;
  }
}

const OUT = resolve(import.meta.dirname, "../.codebot-build/server-update-break-e2e");
const OLD_VERSION = "0.23.0";
const NEW_VERSION = "0.24.0";
const t = translateFor("en");
const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

mkdirSync(OUT, { recursive: true });
const report: Record<string, string | boolean> = { passed: false };
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
  await page.addInitScript(() => {
    let api: Window["codebot"];
    const states = new Map<string, ServerSummary["state"]>();
    const listeners = new Set<(servers: ServerSummary[]) => void>();
    Object.defineProperty(window, "codebot", {
      configurable: true,
      get: () => api,
      set: (value: Window["codebot"]) => {
        api = value;
        if (!value) return;
        const { list, onEvent } = value.servers;
        const seen = (servers: ServerSummary[]) =>
          servers.map((server) => ({ ...server, state: states.get(server.id) ?? server.state }));
        value.servers.list = async () => seen(await list());
        value.servers.onEvent = (listener) => {
          const changed = (servers: ServerSummary[]) => listener(seen(servers));
          listeners.add(changed);
          const stop = onEvent(changed);
          return () => {
            listeners.delete(changed);
            return stop();
          };
        };
        window.testServerState = async (serverId, state) => {
          states.set(serverId, state);
          const servers = await list();
          for (const listener of listeners) listener(servers);
        };
        const read = value.hostAdmin.getUpdateStatus;
        value.hostAdmin.getUpdateStatus = async (serverId) => ({ ...(await read(serverId)), ...window.testHostStatus });
      },
    });
  });
  await page.goto(`${storybook}/iframe.html?id=app--remote-host-update&viewMode=story`);
  await page.waitForFunction(() => window.testServerState !== undefined);
  const servers = await page.evaluate(() => window.codebot.servers.list());
  const from = servers.find((server) => server.active);
  const host = servers.find((server) => server.kind === "remote");
  assert.ok(from && host, "The preview needs its own computer and another computer.");
  const { name } = host;

  await page.getByRole("button", { name: t("server.menu.open", { name: from.name }), exact: true }).click();
  await page.getByRole("menuitem", { name: new RegExp(`^${name},`, "u") }).click();
  const dialog = page.getByRole("alertdialog");
  const says = (part: string) => dialog.filter({ hasText: part }).waitFor({ timeout: 20_000 });
  await says(t("server.update.dialog.offerTitle", { name, version: NEW_VERSION }));
  await dialog.locator('[data-slot="switch-control"]').click();
  await dialog.getByRole("button", { name: t("server.update.dialog.updateNow"), exact: true }).click();

  const starting = t("server.update.dialog.restartRunning", { version: NEW_VERSION });
  const change = (state: ServerSummary["state"]) =>
    page.evaluate(([id, next]) => window.testServerState?.(id, next), [host.id, state] as const);
  await says(starting);

  await change("offline");
  await page.waitForTimeout(1500);
  await change("online");
  await page.waitForTimeout(8000);
  report.afterBreak = await dialog.innerText();
  await page.screenshot({ path: resolve(OUT, "after-break.png") });
  assert.ok(
    !report.afterBreak.includes(t("server.update.dialog.notInstalled", { name, current: OLD_VERSION })),
    `The window says that the update failed while the other computer installs it: ${report.afterBreak}`,
  );
  assert.ok(report.afterBreak.includes(starting), `The window does not follow the update: ${report.afterBreak}`);

  await change("offline");
  await page.evaluate((currentVersion) => {
    window.testHostStatus = { phase: "up-to-date", currentVersion, availableVersion: null, restart: null };
  }, NEW_VERSION);
  await page.waitForTimeout(1500);
  await change("online");
  await says(t("server.update.dialog.doneTitle", { name, version: NEW_VERSION }));
  report.atTheEnd = await dialog.innerText();
  await page.screenshot({ path: resolve(OUT, "done.png") });
  report.passed = true;
} finally {
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  await browser.close();
}
