import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { redactText } from "@codebot/logging";
import { app, BrowserWindow, webContents } from "electron";
import { BrowserHost } from "../src/backend/browser-host";
import { runCauseEffect } from "../src/backend/effect-boundary";
import type { DynamicToolCallParams } from "../src/backend/protocol";
import { browserSwitchControl, createBrowserSwitchPreferenceStore } from "../src/main/browser-switch-store";
import { browserTabLimitControl, createBrowserTabLimitPreferenceStore } from "../src/main/browser-tab-limit-store";

const argument = (name: string) => {
  const value = process.argv.find((item) => item.startsWith(`--${name}=`))?.slice(name.length + 3);
  if (!value) throw new Error(`Missing ${name}.`);
  return value;
};
const fixtureRoot = argument("fixture-root");
const reportPath = argument("report-path");
const IDLE_CLOSE_MS = 400;
const OTHER_AGENT_EVICT_MS = 5_000;
const STATE_DEADLINE_MS = 15_000;
const cases: string[] = [];
let callCount = 0;

const server = createServer((request, response) => {
  response.setHeader("Content-Type", "text/html; charset=utf-8");
  response.end(`<!doctype html><title>Fixture ${request.url ?? ""}</title><p>Fixture page</p>`);
});

void main().catch(async (error) => {
  process.stderr.write(`${redactText(String(error instanceof Error ? error.stack : error))}\n`);
  await writeFile(reportPath, `${JSON.stringify({ status: "failed", cases }, null, 2)}\n`);
  app.exit(1);
});

function pageCount(url: string): number {
  return webContents.getAllWebContents().filter((contents) => contents.getURL().startsWith(url)).length;
}

async function until(label: string, check: () => boolean): Promise<void> {
  const deadline = Date.now() + STATE_DEADLINE_MS;
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`Timed out: ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

function resultText(result: { contentItems: readonly unknown[] }): string {
  return JSON.stringify(result.contentItems);
}

async function main(): Promise<void> {
  app.setPath("userData", join(fixtureRoot, "profile"));
  app.setPath("sessionData", join(fixtureRoot, "session"));
  if (process.platform === "darwin") app.setActivationPolicy("accessory");
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  assert(address && typeof address === "object", "Fixture server address missing.");
  const origin = `http://127.0.0.1:${address.port}`;
  await app.whenReady();
  const window = new BrowserWindow({
    show: false,
    focusable: false,
    webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
  });
  const switchStore = createBrowserSwitchPreferenceStore(join(fixtureRoot, "browser-switch.json"));
  const limitStore = createBrowserTabLimitPreferenceStore(join(fixtureRoot, "browser-tab-limit.json"));
  await runCauseEffect(switchStore.load());
  await runCauseEffect(limitStore.load());

  const tool = (host: BrowserHost, agent: string, name: string, args: DynamicToolCallParams["arguments"]) =>
    runCauseEffect(
      host.handleDynamicTool({
        namespace: "codebot_browser",
        tool: name,
        arguments: args,
        ownerAgentId: agent,
        threadId: `${agent}-thread`,
        turnId: `${agent}-turn`,
        callId: `call-${++callCount}`,
      }),
    );
  const openTab = async (host: BrowserHost, agent: string, path: string) => {
    const before = new Set(host.listTabs().map((tab) => tab.id));
    const result = await tool(host, agent, "open", { url: `${origin}${path}` });
    assert.equal(result.success, true, resultText(result));
    host.endControl(`${agent}-thread`, `${agent}-turn`);
    const opened = host.listTabs().find((tab) => !before.has(tab.id));
    assert.ok(opened, `The tab of ${path} is missing.`);
    return opened;
  };
  const ids = (host: BrowserHost) => host.listTabs().map((tab) => tab.id);
  const runningThreads = new Set<string>();
  const openPopup = async (host: BrowserHost, path: string, from: string) => {
    const before = new Set(ids(host));
    const opener = webContents.getAllWebContents().find((contents) => contents.getURL() === `${origin}${from}`);
    assert.ok(opener, `The page ${from} is missing.`);
    await opener.executeJavaScript(`window.open(${JSON.stringify(`${origin}${path}`)}); true`);
    await until(`the popup ${path} opens`, () => host.listTabs().some((tab) => !before.has(tab.id)));
    const popup = host.listTabs().find((tab) => !before.has(tab.id));
    assert.ok(popup);
    return popup;
  };

  const host = new BrowserHost(window, join(fixtureRoot, "downloads"), join(fixtureRoot, "tabs.json"), {
    enabled: () => switchStore.get().enabled,
    agentTabLimit: () => limitStore.get().limit,
    otherAgentTabEvictMs: OTHER_AGENT_EVICT_MS,
    threadRunning: (threadId) => runningThreads.has(threadId),
  });
  const browserSwitch = browserSwitchControl(switchStore, host);
  const tabLimit = browserTabLimitControl(limitStore, host);

  assert.equal(tabLimit.get().limit, 3);
  await runCauseEffect(tabLimit.set(2));
  const first = await openTab(host, "agent-a", "/a");
  const listed = host.listTabs()[0];
  assert.ok(listed);
  assert.equal(listed.ownerAgentId, "agent-a");
  assert.equal(listed.title, "Fixture /a");
  assert.equal(listed.url, `${origin}/a`);
  assert.equal(typeof listed.lastUsedAt, "number");
  assert.equal(listed.shown, undefined);
  const agentList = await tool(host, "agent-a", "list_tabs", {});
  assert.ok(!resultText(agentList).includes("lastUsedAt"));
  cases.push("the tab list has the agent, title, address, last use and the hidden state");

  const second = await openTab(host, "agent-a", "/b");
  assert.deepEqual(ids(host), [first.id, second.id]);
  runningThreads.add("agent-a-thread");
  const busyOther = await tool(host, "agent-b", "open", { url: `${origin}/c` });
  assert.equal(busyOther.success, false);
  assert.match(resultText(busyOther), /tab limit is reached: agents have 2 of 2 tabs open/);
  assert.deepEqual(ids(host), [first.id, second.id]);
  assert.equal(pageCount(`${origin}/c`), 0);
  cases.push("a tab that another working agent used a moment ago stays, and the new tab gets the limit message");

  await new Promise((resolve) => setTimeout(resolve, OTHER_AGENT_EVICT_MS + 100));
  const third = await openTab(host, "agent-b", "/c");
  assert.deepEqual(ids(host), [second.id, third.id]);
  assert.equal(pageCount(`${origin}/a`), 0);
  const closedForLimit = await tool(host, "agent-a", "snapshot", { tabId: first.id });
  assert.equal(closedForLimit.success, false);
  assert.match(resultText(closedForLimit), /tab limit for agents was reached/);
  runningThreads.clear();
  cases.push("at the limit, a new tab closes the least recently used free tab and tells its agent why");

  const fourth = await openTab(host, "agent-b", "/d");
  assert.deepEqual(ids(host), [second.id, fourth.id]);
  cases.push("at the limit, an agent's own free tab closes before the tab of another agent");

  await runCauseEffect(host.beginTakeover(second.id));
  await runCauseEffect(host.beginTakeover(fourth.id));
  const refused = await tool(host, "agent-a", "open", { url: `${origin}/e` });
  assert.equal(refused.success, false);
  assert.match(resultText(refused), /tab limit is reached: agents have 2 of 2 tabs open/);
  assert.equal(pageCount(`${origin}/e`), 0);
  assert.deepEqual(ids(host), [second.id, fourth.id]);
  host.endTakeover(second.id);
  host.endTakeover(fourth.id);
  cases.push("when every tab is in use, the agent gets the tab limit message and no tab opens");

  const userTab = await runCauseEffect(host.open(`${origin}/mine`, "agent-a-thread", "agent-a"));
  assert.equal(host.listTabs().find((tab) => tab.id === userTab.id)?.userOpened, true);
  assert.deepEqual(ids(host), [second.id, fourth.id, userTab.id]);
  const afterUserTab = await openTab(host, "agent-a", "/after-user");
  assert.ok(ids(host).includes(userTab.id));
  assert.equal(ids(host).length, 3);
  cases.push("a tab that the user opens does not count to the limit and is not closed for an agent");

  await runCauseEffect(tabLimit.set(1));
  assert.deepEqual(ids(host), [userTab.id, afterUserTab.id]);
  await runCauseEffect(tabLimit.set(2));
  cases.push("a lower limit closes the extra free tabs");

  await openTab(host, "agent-b", "/full");
  const popup = await openPopup(host, "/popup", "/after-user");
  assert.equal(ids(host).length, 4);
  assert.ok(ids(host).includes(popup.id));
  assert.ok(ids(host).includes(afterUserTab.id));
  await runCauseEffect(host.closeAll());
  cases.push("a popup of an agent tab opens at the limit and closes no other tab");

  const keepA = await openTab(host, "agent-a", "/keep-a");
  const keepB = await openTab(host, "agent-a", "/keep-b");
  const [raceOne, raceTwo] = await Promise.all([
    tool(host, "agent-a", "open", { url: `${origin}/race-1` }),
    tool(host, "agent-a", "open", { url: `${origin}/race-2` }),
  ]);
  host.endControl("agent-a-thread", "agent-a-turn");
  assert.equal(raceOne.success, true, resultText(raceOne));
  assert.equal(raceTwo.success, true, resultText(raceTwo));
  assert.ok(!ids(host).includes(keepA.id) && !ids(host).includes(keepB.id));
  assert.equal(ids(host).length, 2);
  await runCauseEffect(host.closeAll());
  await runCauseEffect(tabLimit.set(3));
  cases.push("two tabs that one agent opens at the same time at the limit both open");

  await openTab(host, "agent-a", "/f");
  await openTab(host, "agent-b", "/g");
  const processIds = host.tabProcessIds();
  assert.ok(processIds.length > 0);
  const [one] = ids(host);
  assert.ok(one);
  await runCauseEffect(host.close(one));
  assert.equal(host.listTabs().length, 1);
  await runCauseEffect(host.closeAll());
  assert.equal(host.listTabs().length, 0);
  assert.equal(pageCount(origin), 0);
  await until("the page processes of closed tabs exit", () => {
    const running = new Set(app.getAppMetrics().map((metric) => metric.pid));
    return processIds.every((pid) => !running.has(pid));
  });
  cases.push("close and close all remove the tabs and their page processes exit");

  await openTab(host, "agent-a", "/h");
  await runCauseEffect(browserSwitch.set(false));
  assert.equal(host.listTabs().length, 0);
  assert.equal(pageCount(origin), 0);
  const off = await tool(host, "agent-a", "open", { url: `${origin}/i` });
  assert.equal(off.success, false);
  assert.match(resultText(off), /browser is off/i);
  assert.equal(pageCount(origin), 0);
  await runCauseEffect(browserSwitch.set(true));
  cases.push("with the switch off, open tabs close and an agent cannot open a page");
  await runCauseEffect(host.destroy());

  const idleHost = new BrowserHost(window, join(fixtureRoot, "downloads"), join(fixtureRoot, "idle-tabs.json"), {
    enabled: () => switchStore.get().enabled,
    agentTabLimit: () => limitStore.get().limit,
    idleCloseMs: IDLE_CLOSE_MS,
    tabSleep: { sweepMs: 100, awakeGraceMs: 60_000 },
  });
  const idle = await openTab(idleHost, "agent-a", "/idle");
  const idleSince = Date.now();
  await until("an idle agent tab closes", () => idleHost.listTabs().length === 0);
  assert.ok(Date.now() - idleSince >= IDLE_CLOSE_MS - 100);
  await until("the page of the idle tab closes", () => pageCount(`${origin}/idle`) === 0);
  const closedForIdle = await tool(idleHost, "agent-a", "snapshot", { tabId: idle.id });
  assert.equal(closedForIdle.success, false);
  assert.match(resultText(closedForIdle), /no agent used it for 1 minute/);
  cases.push("an agent tab that no agent used for the idle time closes and its agent learns why");

  const held = await openTab(idleHost, "agent-a", "/held");
  await runCauseEffect(idleHost.beginTakeover(held.id));
  await new Promise((resolve) => setTimeout(resolve, IDLE_CLOSE_MS * 4));
  assert.deepEqual(ids(idleHost), [held.id]);
  idleHost.endTakeover(held.id);
  await until("the tab closes after the takeover ends", () => idleHost.listTabs().length === 0);
  cases.push("a tab in a takeover stays open and closes when it is idle after the takeover");

  const mine = await runCauseEffect(idleHost.open(`${origin}/mine-idle`, "agent-a-thread", "agent-a"));
  const opener = await openTab(idleHost, "agent-a", "/opener");
  const child = await openPopup(idleHost, "/child", "/opener");
  const usedUntil = Date.now() + IDLE_CLOSE_MS * 4;
  while (Date.now() < usedUntil) {
    const read = await tool(idleHost, "agent-a", "snapshot", { tabId: child.id });
    assert.equal(read.success, true, resultText(read));
    idleHost.endControl("agent-a-thread", "agent-a-turn");
    await new Promise((resolve) => setTimeout(resolve, IDLE_CLOSE_MS / 4));
  }
  assert.ok(ids(idleHost).includes(opener.id));
  assert.ok(ids(idleHost).includes(child.id));
  await until("the opener and its popup close when both are idle", () => ids(idleHost).length === 1);
  assert.deepEqual(ids(idleHost), [mine.id]);
  await runCauseEffect(idleHost.close(mine.id));
  cases.push(
    "a tab with a popup that an agent uses stays open, and a tab that the user opened does not close when idle",
  );

  const working = await openTab(idleHost, "agent-a", "/working");
  await tool(idleHost, "agent-a", "wait_for", {
    tabId: working.id,
    text: "Text that never appears",
    timeoutMs: IDLE_CLOSE_MS * 5,
  });
  assert.deepEqual(ids(idleHost), [working.id]);
  idleHost.endControl("agent-a-thread", "agent-a-turn");
  await until("the tab closes after the step ends", () => idleHost.listTabs().length === 0);
  cases.push("a tab where an agent is in a step stays open");

  await runCauseEffect(idleHost.destroy());
  window.destroy();
  server.close();
  await writeFile(reportPath, `${JSON.stringify({ status: "passed", cases }, null, 2)}\n`);
  app.exit(0);
}
