import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import type { HostUpdateStatus, ServerSummary } from "@codebot/contracts/ipc";
import { translateFor } from "@codebot/i18n";
import { chromium, type Page } from "playwright-core";
import { RAIL_PINS_STORAGE_KEY } from "../src/renderer/src/layout-constants";

declare global {
  interface Window {
    testServer?: (serverId: string, state: ServerSummary["state"]) => Promise<void>;
    testHostStatus?: Partial<HostUpdateStatus>;
  }
}

const OUT = resolve(import.meta.dirname, "../.codebot-build/other-computer-update-e2e");
const OLD_VERSION = "0.23.0";
const NEW_VERSION = "0.24.0";
const t = translateFor("en");
const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

mkdirSync(OUT, { recursive: true });
const report: Record<string, string> = {};
const failed: string[] = [];
const browser = await chromium.launch();

const say = (line: string) => process.stdout.write(`${line}\n`);

function check(name: string, passed: boolean, detail: string): void {
  report[name] = `${passed ? "PASS" : "FAIL"} ${detail}`;
  say(`${passed ? "PASS" : "FAIL"} ${name}`);
  if (passed) return;
  failed.push(name);
  say(detail);
}

async function open(): Promise<{ page: Page; own: ServerSummary; host: ServerSummary }> {
  const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
  await page.addInitScript(
    ({ pins, newest }) => {
      localStorage.setItem(pins, JSON.stringify({ computers: true }));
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
          window.testServer = async (serverId, state) => {
            states.set(serverId, state);
            const servers = await list();
            for (const listener of listeners) listener(servers);
          };
          const read = value.hostAdmin.getUpdateStatus;
          value.hostAdmin.getUpdateStatus = async (serverId) => ({
            ...(await read(serverId)),
            ...window.testHostStatus,
          });
          const ownStatus = value.update.getStatus;
          value.update.getStatus = async () => ({ ...(await ownStatus()), availableVersion: newest });
        },
      });
    },
    { pins: RAIL_PINS_STORAGE_KEY, newest: NEW_VERSION },
  );
  await page.goto(`${storybook}/iframe.html?id=app--remote-host-update&viewMode=story`);
  await page.waitForFunction(() => window.testServer !== undefined);
  const servers = await page.evaluate(() => window.codebot.servers.list());
  const own = servers.find((server) => server.active);
  const host = servers.find((server) => server.kind === "remote");
  assert.ok(own && host, "The preview needs its own computer and another computer.");
  return { page, own, host };
}

const change = (page: Page, serverId: string, state: ServerSummary["state"]) =>
  page.evaluate(([id, next]) => window.testServer?.(id, next), [serverId, state] as const);

const answer = (page: Page, status: Partial<HostUpdateStatus>) =>
  page.evaluate((next) => {
    window.testHostStatus = next;
  }, status);

const updated: Partial<HostUpdateStatus> = {
  phase: "up-to-date",
  currentVersion: NEW_VERSION,
  availableVersion: null,
  restart: null,
};

async function startInTheWindow() {
  const { page, own, host } = await open();
  await page.getByRole("button", { name: t("server.menu.open", { name: own.name }), exact: true }).click();
  await page.getByRole("menuitem", { name: new RegExp(`^${host.name},`, "u") }).click();
  const dialog = page.getByRole("alertdialog");
  await dialog
    .filter({ hasText: t("server.update.dialog.offerTitle", { name: host.name, version: NEW_VERSION }) })
    .waitFor();
  await dialog.locator('[data-slot="switch-control"]').click();
  await dialog.getByRole("button", { name: t("server.update.dialog.updateNow"), exact: true }).click();
  await dialog
    .filter({ hasText: t("server.update.dialog.restartRunning", { version: NEW_VERSION }) })
    .waitFor({ timeout: 20_000 });
  return { page, host, dialog };
}

async function shortBreak(): Promise<void> {
  const { page, host, dialog } = await startInTheWindow();
  await change(page, host.id, "offline");
  await page.waitForTimeout(1500);
  await change(page, host.id, "online");
  await page.waitForTimeout(8000);
  const text = await dialog.innerText();
  await page.screenshot({ path: resolve(OUT, "window-after-break.png") });
  check(
    "the window follows the update after a short break of the network",
    text.includes(t("server.update.dialog.restartRunning", { version: NEW_VERSION })) &&
      !text.includes(t("server.update.dialog.notInstalled", { name: host.name, current: OLD_VERSION })),
    text,
  );
  await change(page, host.id, "offline");
  await answer(page, updated);
  await page.waitForTimeout(1500);
  await change(page, host.id, "online");
  await page.waitForTimeout(3000);
  const end = await dialog.innerText();
  await page.screenshot({ path: resolve(OUT, "window-done.png") });
  check(
    "the window says that the other computer has the new version",
    end.includes(t("server.update.dialog.doneTitle", { name: host.name, version: NEW_VERSION })),
    end,
  );
  await page.close();
}

async function refusedInstall(): Promise<void> {
  const { page, host, dialog } = await startInTheWindow();
  await answer(page, { phase: "ready", progress: 100, restart: null });
  await page.waitForTimeout(3000);
  const text = await dialog.innerText();
  await page.screenshot({ path: resolve(OUT, "window-refused.png") });
  check(
    "the window says why the other computer did not install the update",
    text.includes(t("server.update.status.installFailed", { name: host.name })),
    text,
  );
  await page.close();
}

async function startOnThePage() {
  const { page, host } = await open();
  const rail = (key: "app.rail.computers" | "app.rail.agents") =>
    page.locator(`.window-rail-button[aria-label="${t(key)}"]`).click();
  await rail("app.rail.computers");
  const button = page.getByRole("button", { name: t("remoteDesktop.computers.update.button", { name: host.name }) });
  await button.click();
  const list = page.locator(".computers-page");
  await list.filter({ hasText: t("remoteDesktop.computers.update.restarting") }).waitFor({ timeout: 20_000 });
  return { page, host, list, button, rail };
}

async function anotherPageMeanwhile(): Promise<void> {
  const { page, host, list, rail } = await startOnThePage();
  await rail("app.rail.agents");
  await list.waitFor({ state: "detached" });
  await change(page, host.id, "offline");
  await answer(page, updated);
  await page.waitForTimeout(6000);
  await change(page, host.id, "online");
  await rail("app.rail.computers");
  await list.waitFor();
  await page.waitForTimeout(3000);
  const text = await list.innerText();
  await page.screenshot({ path: resolve(OUT, "page-after-restart.png") });
  check(
    "the page shows the normal state of a computer that restarted while the user was on another page",
    !text.includes(t("remoteDesktop.computers.update.restarting")),
    text,
  );
  await page.close();
}

async function failedInstall(): Promise<void> {
  const { page, host, list, button } = await startOnThePage();
  await answer(page, { phase: "error", errorCode: "install_failed", restart: null });
  const said = await page
    .getByText(t("server.update.status.installFailed", { name: host.name }))
    .first()
    .waitFor({ timeout: 10_000 })
    .then(
      () => true,
      () => false,
    );
  const text = await list.innerText();
  await page.screenshot({ path: resolve(OUT, "page-failed.png") });
  check("the page says that the other computer did not install the update", said, text);
  check("the button Update is back after a failed install", await button.isVisible(), text);
  await page.close();
}

try {
  for (const scenario of [shortBreak, refusedInstall, anotherPageMeanwhile, failedInstall])
    await scenario().catch((error: unknown) => check(scenario.name, false, String(error)));
} finally {
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  await browser.close();
}
say(`RESULT: ${failed.length === 0 ? "PASS" : "FAIL"}`);
process.exit(failed.length === 0 ? 0 : 1);
