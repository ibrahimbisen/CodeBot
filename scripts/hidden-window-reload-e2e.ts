import assert from "node:assert/strict";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { say, sleep } from "./chat-e2e-support";
import { until, World, waitForTurn } from "./server-connection-e2e/world";

const SCROLL = ".conversation-scroll:not(.agent-thread-scroll)";
const RELOADING = "Reloading the hidden main window to free its memory.";
const KEEPS = "The hidden main window keeps its page for now.";
const DRAFT = "a sentence that is not sent yet";
const LONG = "words that make this chat long enough to scroll ".repeat(12).trim();
const world = new World({
  noClientApp: true,
  appEnvironment: () => ({
    CODEBOT_SHELL_TEST_HIDDEN_MAIN: "1",
    CODEBOT_DEV_HIDDEN_RELOAD_SECONDS: "8",
    CODEBOT_DEV_HIDDEN_RELOAD_GAP_SECONDS: "45",
    CODEBOT_DEV_HIDDEN_RELOAD_LIMIT_MB: "40",
  }),
});

interface PageState {
  mark: boolean;
  chat: string;
  draft: string;
  text: string;
  fromEnd: number;
}

const log = () => readFileSync(world.host.log, "utf8");
const count = (text: string) => log().split(text).length - 1;
const pagePid = async () =>
  (await world.host.call<{ webContent: number }>(`async () => window.__TAURI__.core.invoke("shell_test_processes")`))
    .webContent;
const state = () =>
  world.host.call<PageState>(
    `async (selector) => {
      const view = document.querySelector(selector);
      return {
        mark: window.__samePage === true,
        chat: document.querySelector(".conversation-header, .window-tab[data-active]")?.textContent ?? document.title,
        draft: document.querySelector(".composer-wrap [contenteditable]")?.textContent ?? "",
        text: view?.textContent ?? "",
        fromEnd: view ? Math.round(view.scrollHeight - view.scrollTop - view.clientHeight) : -1,
      };
    }`,
    SCROLL,
  );
const send = (agentId: string, text: string) =>
  world.host.call(
    `async ({ agentId, text }) => { await window.codebot.agent.sendMessage({ agentId, text, clientMessageId: crypto.randomUUID() }); return true; }`,
    { agentId, text },
  );
const messages = (agentId: string) =>
  world.host.call<{ active: string | null; texts: string[] }>(
    `async (agentId) => { const page = await window.codebot.agent.readConversationPage({ agentId, anchor: { type: "latest" }, limit: 100 }); return { active: page.activeTurnId, texts: page.messages.map((message) => message.author + ":" + message.text) }; }`,
    agentId,
  );

let failed = false;
try {
  await waitForTurn(1);
  world.runDir = mkdtempSync(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "hidden-reload-"));
  world.accountPort = 0;
  await world.startAccount();
  world.closers.push(() => world.service.stop());
  await world.startHostApp();
  const create = (name: string) =>
    world.host.call<string>(
      `async (name) => (await window.codebot.agent.createAgent({ name, description: "Test", avatarSeed: crypto.randomUUID(), avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
      name,
    );
  await create("Other chat");
  const agentId = await create("Working chat");
  await sleep(8_000);
  for (let index = 1; index <= 12; index += 1) {
    await send(agentId, `${LONG} say ${index}`);
    await until(
      `answer ${index}`,
      () => messages(agentId),
      (page) => page.active === null && page.texts.some((text) => text.includes(`say ${index} [done`)),
      90_000,
    );
  }
  await world.host.call(
    `async (agentId) => { const page = await window.codebot.agent.readConversationPage({ agentId, anchor: { type: "latest" }, limit: 100 }); await window.codebot.agent.markConversationRead({ agentId, throughMessageId: page.messages.at(-1).id }); return true; }`,
    agentId,
  );
  for (const name of ["Other chat", "Working chat"]) {
    await world.host.call(
      `async (name) => { [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes(name))?.click(); return true; }`,
      name,
    );
    await sleep(2_000);
  }
  await world.host.call(
    `async (text) => { const box = document.querySelector(".composer-wrap [contenteditable]"); box.focus(); document.execCommand("insertText", false, text); box.blur(); window.__samePage = true; return true; }`,
    DRAFT,
  );
  await sleep(1_500);
  const pidBefore = await pagePid();
  const reloads = count(RELOADING);
  await send(agentId, "[claude crowd] seconds=70 helpers=3");
  await until(
    "the agent works",
    () => messages(agentId),
    (page) => page.active !== null,
    20_000,
  );
  const before = await state();
  say(`before: page ${pidBefore}, from the end ${before.fromEnd}, draft "${before.draft}"`);
  assert.equal(before.draft, DRAFT, "the draft was not written");
  await until(
    "the hidden window loads again",
    async () => count(RELOADING),
    (found) => found > reloads,
    110_000,
  );
  const during = await until(
    "the new page",
    () => state().catch(() => null),
    (page) => page !== null && !page.mark && page.text.length > 50,
    60_000,
  );
  const work = await messages(agentId);
  const pidAfter = await pagePid();
  say(
    `after: page ${pidAfter}, agent works ${work.active !== null}, from the end ${during?.fromEnd}, draft "${during?.draft}"`,
  );
  assert.notEqual(pidAfter, pidBefore, "the page has no new process");
  assert.ok(work.active !== null, "the agent did not work during the reload");
  await sleep(3_000);
  const shown = await state();
  assert.equal(shown.draft, DRAFT, "the draft is lost");
  assert.ok(shown.fromEnd <= 4, `the chat is ${shown.fromEnd} px from its end`);
  const done = await until(
    "the agent ends its work",
    () => messages(agentId),
    (page) => page.active === null,
    120_000,
  );
  await sleep(2_000);
  const end = await state();
  const last =
    done.texts
      .at(-1)
      ?.replace(/^\w+:/u, "")
      .replace(/[^\p{L}\p{N}]/gu, "")
      .slice(-24) ?? "";
  say(
    `end: ${done.texts.length} messages, the last one is shown: ${end.text.replace(/[^\p{L}\p{N}]/gu, "").includes(last)}`,
  );
  assert.ok(end.text.replace(/[^\p{L}\p{N}]/gu, "").includes(last), "the last answer is not in the chat");
  for (let index = 1; index <= 12; index += 1)
    assert.ok(
      done.texts.some((text) => text.startsWith("user:") && text.endsWith(`say ${index}`)),
      `question ${index} is lost`,
    );
  const again = count(RELOADING);
  await world.host.call(`async () => { window.__samePage = true; return true; }`);
  await until(
    "the next reload",
    async () => count(RELOADING),
    (found) => found > again,
    90_000,
  );
  await until(
    "the next page",
    () => state().catch(() => null),
    (page) => page !== null && !page.mark && page.text.length > 50,
    60_000,
  );
  await sleep(3_000);
  await world.host.call(
    `async (selector) => { window.__samePage = true; const view = document.querySelector(selector); for (let step = 0; step < 10; step += 1) { view.dispatchEvent(new WheelEvent("wheel", { deltaY: -100, bubbles: true })); view.scrollTop -= 100; view.dispatchEvent(new Event("scroll")); await new Promise((done) => setTimeout(done, 60)); } return view.scrollHeight; }`,
    SCROLL,
  );
  await sleep(1_000);
  const reading = await state();
  say(`the user reads old messages, ${reading.fromEnd} px from the end`);
  assert.ok(reading.fromEnd > 80, "the chat did not scroll up");
  const kept = count(KEEPS);
  const later = count(RELOADING);
  await until(
    "the check while the user reads old messages",
    async () => count(KEEPS),
    (found) => found > kept,
    90_000,
  );
  assert.equal(count(RELOADING), later, "the window loaded again while the user reads old messages");
  assert.ok((await state()).mark, "the page is new while the user reads old messages");
  say("the window keeps its page while old messages are in view");
} catch (error) {
  failed = true;
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  for (const line of log()
    .split("\n")
    .filter((line) => line.includes("hidden"))
    .slice(-6))
    say(line.slice(0, 300));
} finally {
  await world.stop();
}
say(`RESULT: ${failed ? "FAIL" : "PASS"}`);
process.exit(failed ? 1 : 0);
