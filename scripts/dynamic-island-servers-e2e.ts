import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { type DynamicIslandAction, isDynamicIslandAction } from "@codebot/contracts/ipc";
import { chromium, type Locator, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/dynamic-island-servers");
const option = (name: string) => process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(`--${name}=`.length);
const storybook = option("storybook");
const browserExecutable = option("browser-executable");
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");

const STORY = "window-dynamic-island-servers";
const REQUEST = { agentId: "developer", requestId: "request-1" };
const SERVERS = ["MacBook", "Studio", "Office Mac mini"];

interface Report {
  cases: string[];
  failures: string[];
  pageErrors: string[];
  passed: boolean;
}

const report: Report = { cases: [], failures: [], pageErrors: [], passed: false };
const island = (page: Page) => page.getByRole("main", { name: /^CodeBot (MacBook notch|Dynamic Island)$/ });
const requests = (page: Page) => page.getByRole("region", { name: "Needs you", exact: true });
const work = (page: Page) => page.getByRole("region", { name: "Working", exact: true });
const waitingServers = (page: Page) => requests(page).locator("h3 .island-server-name");
const request = (page: Page, server: string): Locator =>
  requests(page).getByRole("button", { name: new RegExp(`^Server ${server} Developer`, "u") });

async function open(page: Page, story: string, query = "&notch-width=192&notch-height=32"): Promise<void> {
  await page.goto(`${storybook}/iframe.html?id=${STORY}--${story}&viewMode=story${query}`);
  await page.getByRole("list", { name: "Island actions" }).waitFor({ state: "attached", timeout: 120_000 });
  await page
    .getByRole("button", { name: /Developer/ })
    .first()
    .waitFor({ timeout: 60_000 });
}

async function step(page: Page, name: string): Promise<void> {
  await page.getByRole("button", { name, exact: true }).click();
}

async function settle(page: Page): Promise<void> {
  await page.waitForTimeout(900);
}

async function picture(page: Page, name: string): Promise<void> {
  await page.waitForLoadState("networkidle");
  await page.waitForTimeout(2_500);
  await page.screenshot({ path: resolve(OUT, `${name}.png`), clip: { x: 250, y: 0, width: 700, height: 640 } });
}

async function expandIsland(page: Page): Promise<void> {
  await page.locator(".dynamic-island-shell").hover();
  const all = page.getByRole("button", { name: /^Show all/ });
  await work(page).or(all).first().waitFor();
  if (await all.isVisible()) await all.click();
}

async function seesInside(page: Page, target: Locator): Promise<void> {
  await settle(page);
  const board = await page.getByRole("region", { name: "Agent status", exact: true }).boundingBox();
  const box = await target.boundingBox();
  assert.ok(board && box, "The target has no place on the page.");
  assert.ok(
    box.x >= board.x - 1 &&
      box.y >= board.y - 1 &&
      box.x + box.width <= board.x + board.width + 1 &&
      box.y + box.height <= board.y + board.height + 1,
    `The target is not fully inside the island: ${JSON.stringify({ board, box })}`,
  );
}

async function closeIsland(page: Page): Promise<void> {
  await page.mouse.move(600, 700);
  await page.locator('.dynamic-island[data-state="compact"]').waitFor({ timeout: 25_000 });
}

async function lastAction(page: Page): Promise<DynamicIslandAction> {
  const text = await page.getByRole("list", { name: "Island actions" }).getByRole("listitem").last().textContent();
  const action = JSON.parse(text ?? "null");
  assert.ok(isDynamicIslandAction(action), "The island sent an action that the app refuses.");
  return action;
}

async function check(page: Page, name: string, run: () => Promise<void>): Promise<void> {
  try {
    await run();
    report.cases.push(name);
  } catch (error) {
    report.failures.push(`${name} ${error instanceof Error ? error.message : String(error)}`);
    await page.screenshot({ path: resolve(OUT, `failure-${report.failures.length}.png`) });
  }
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch(
  browserExecutable ? { executablePath: resolve(browserExecutable), args: ["--no-sandbox"] } : { channel: "chrome" },
);
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 800 }, deviceScaleFactor: 2 });
  page.setDefaultTimeout(15_000);
  page.setDefaultNavigationTimeout(300_000);
  page.on("pageerror", (error) => report.pageErrors.push(error.message));
  await open(page, "three-servers");

  await check(page, "One question names its server in the open island and above the answer.", async () => {
    await open(page, "three-servers");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Ask one question");
    await request(page, "Studio").waitFor();
    await requests(page).getByText("Answer goes to Studio", { exact: true }).waitFor();
    await picture(page, "one-question");
  });

  await check(page, "The small island names the server that asks, also for a screen reader.", async () => {
    await closeIsland(page);
    await page.getByRole("button", { name: /on server Studio/ }).waitFor({ timeout: 25_000 });
    await island(page).getByText("Studio", { exact: true }).first().waitFor();
    await picture(page, "one-question-small");
  });

  await check(page, "Three servers ask at once: each request names its server.", async () => {
    await step(page, "Ask on every server");
    for (const server of SERVERS) await request(page, server).waitFor();
    for (const server of SERVERS)
      await seesInside(page, waitingServers(page).filter({ hasText: new RegExp(`^${server}$`, "u") }));
    await picture(page, "three-servers");
  });

  await check(page, "The small island tells a screen reader every server that asks.", async () => {
    await closeIsland(page);
    const label = page.getByRole("button", { name: /on 3 servers/ });
    await label.waitFor({ timeout: 25_000 });
    const name = (await label.getAttribute("aria-label")) ?? "";
    for (const server of SERVERS) assert.ok(name.includes(server), name);
    await picture(page, "three-servers-small");
  });

  await check(page, "Working rows name the server and the known project.", async () => {
    await expandIsland(page);
    for (const server of SERVERS)
      await work(page)
        .getByRole("button", { name: new RegExp(`^Server ${server} Developer`, "u") })
        .waitFor();
    await work(page).getByText("Web shop", { exact: true }).waitFor();
    await requests(page).getByText("Garden plan", { exact: true }).waitFor();
    await picture(page, "three-servers-all");
  });

  await check(page, "An answer goes to the server of its row, and the same request of the others stays.", async () => {
    await request(page, "Studio").click();
    await requests(page).getByRole("button", { name: /^main/ }).click();
    await request(page, "Studio").waitFor({ state: "detached" });
    assert.deepEqual(await lastAction(page), {
      type: "answer-prompt",
      serverId: "studio",
      ...REQUEST,
      answers: { choice: ["main"] },
    });
    await settle(page);
    assert.equal(await request(page, "MacBook").count(), 1, "The same request of MacBook went away.");
    assert.equal(await request(page, "Office Mac mini").count(), 1, "The same request of Office Mac mini went away.");
  });

  await check(
    page,
    "An approval goes to the server of its row, and the same approval of the others stays.",
    async () => {
      await open(page, "three-servers");
      await step(page, "Start work");
      await settle(page);
      await step(page, "Ask for approvals");
      await request(page, "Office Mac mini").waitFor();
      await page.locator(".dynamic-island-shell").hover();
      await request(page, "Office Mac mini").click();
      await requests(page).getByText("Decision goes to Office Mac mini", { exact: true }).waitFor();
      for (const name of ["Decline", "Approve"])
        await seesInside(page, requests(page).getByRole("button", { name, exact: true }));
      await picture(page, "approval");
      await requests(page).getByRole("button", { name: "Approve", exact: true }).click();
      await request(page, "Office Mac mini").waitFor({ state: "detached" });
      assert.deepEqual(await lastAction(page), {
        type: "respond-approval",
        serverId: "office",
        ...REQUEST,
        decision: "accept",
      });
      await settle(page);
      assert.equal(await request(page, "MacBook").count(), 1, "The same approval of MacBook went away.");
      assert.equal(await request(page, "Studio").count(), 1, "The same approval of Studio went away.");
    },
  );

  await check(page, "The finished line names the server.", async () => {
    await open(page, "three-servers");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Finish work");
    await expandIsland(page);
    await island(page)
      .getByText(/Developer on Office Mac mini/)
      .waitFor();
    await picture(page, "finished");
  });

  await check(page, "With one server there is no server name.", async () => {
    await open(page, "one-server");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Ask one question");
    await requests(page).waitFor();
    await settle(page);
    assert.equal(await island(page).getByText("MacBook").count(), 0);
    await picture(page, "one-server");
  });

  await check(page, "With one of two servers connected only requests name the server.", async () => {
    await open(page, "one-connected");
    await step(page, "Start work");
    await settle(page);
    await expandIsland(page);
    await work(page)
      .getByRole("button", { name: /^Developer/ })
      .waitFor();
    assert.equal(await island(page).getByText("MacBook").count(), 0);
    await closeIsland(page);
    await step(page, "Ask one question");
    await request(page, "MacBook").waitFor();
    await picture(page, "one-connected");
  });

  await check(page, "Long server names are cut and still differ, and a screen reader hears them in full.", async () => {
    await open(page, "long-names");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Ask on every server");
    await request(page, "Production builder Berlin east").waitFor();
    await request(page, "Production builder Paris, east").waitFor();
    await settle(page);
    const shown = await requests(page).locator("button .island-server-name").allTextContents();
    assert.equal(new Set(shown).size, 3, shown.join(" | "));
    const cut = await requests(page)
      .locator(".island-server-name")
      .evaluateAll((names) =>
        names.filter((name) => name.scrollWidth > name.clientWidth).map((name) => name.textContent),
      );
    assert.deepEqual(cut, [], "The page cuts a short name again.");
    await seesInside(page, requests(page).getByRole("button", { name: "Answer in CodeBot", exact: true }));
    const waiting = await waitingServers(page).allTextContents();
    assert.equal(new Set(waiting).size, 3, waiting.join(" | "));
    await picture(page, "long-names");
  });

  await check(page, "The decision buttons stay inside the island with a long server name.", async () => {
    await open(page, "long-names");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Ask for approvals");
    const row = request(page, "Production builder Berlin east");
    await row.waitFor();
    await page.locator(".dynamic-island-shell").hover();
    if ((await row.getAttribute("aria-expanded")) !== "true") await row.click();
    await requests(page).getByText("Decision goes to Production builder Berlin east", { exact: true }).waitFor();
    for (const name of ["Review in CodeBot", "Decline", "Approve"])
      await seesInside(page, requests(page).getByRole("button", { name, exact: true }));
    await picture(page, "approval-long-name");
  });

  await check(page, "The island of an external display names the server too.", async () => {
    await open(page, "three-servers", "&display=island");
    await step(page, "Start work");
    await settle(page);
    await step(page, "Ask one question");
    await request(page, "Studio").waitFor();
    await closeIsland(page);
    await page.getByRole("button", { name: /on server Studio/ }).waitFor({ timeout: 25_000 });
    await picture(page, "external-small");
  });

  report.passed = report.failures.length === 0;
} catch (error) {
  report.failures.push(error instanceof Error ? error.message : String(error));
  for (const open of browser.contexts().flatMap((context) => context.pages()))
    await open.screenshot({ path: resolve(OUT, "failure.png") });
} finally {
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  await browser.close();
}
if (!report.passed) process.exitCode = 1;
