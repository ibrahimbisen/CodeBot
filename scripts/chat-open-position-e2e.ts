import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { type Page, webkit } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/chat-open-position-e2e");
const MAIN_SCROLL = ".conversation-scroll:not(.agent-thread-scroll)";
const THREAD_SCROLL = ".agent-thread-scroll";
const PICTURE_DELAY_MS = 300;
const END_TOLERANCE = 4;
const FAST_SWITCHES = 50;
const NEW_MESSAGES = 30;

const storybook = option("storybook");
assert.ok(storybook, "Pass --storybook=<url> with the URL that `bun run storybook` reports.");
const filters = option("stories")?.split(",");

function option(name: string): string | undefined {
  return process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
}

interface Position {
  scrollTop: number;
  maxScrollTop: number;
  fromEnd: number;
  viewHeight: number;
  newLineTop: number | null;
  firstRow: string | null;
}

interface Check {
  name: string;
  position?: Position;
  error?: string;
}

const report: { engine: string; passed: boolean; stories: Record<string, Check[]> } = {
  engine: "webkit",
  passed: false,
  stories: {},
};

async function settled(page: Page, selector = MAIN_SCROLL): Promise<Position> {
  const position = await page.evaluate(async (scrollSelector) => {
    const frame = () => new Promise((done) => requestAnimationFrame(() => done(undefined)));
    const scroller = () => document.querySelector<HTMLElement>(scrollSelector);
    let stable = 0;
    let last = "";
    for (let frames = 0; stable < 12; frames += 1) {
      if (frames > 1200) throw new Error(`The chat did not come to rest: ${last}`);
      await frame();
      const element = scroller();
      const view = element?.getBoundingClientRect();
      const pictures =
        !element || !view
          ? true
          : [...element.querySelectorAll("img")].every((picture) => {
              const box = picture.getBoundingClientRect();
              return picture.complete || box.bottom < view.top || box.top > view.bottom;
            });
      const now = element ? `${element.scrollTop}:${element.scrollHeight}:${element.clientHeight}` : "none";
      stable = now === last && pictures && element ? stable + 1 : 0;
      last = now;
    }
    const element = scroller();
    if (!element) return null;
    const top = element.getBoundingClientRect().top;
    const newLine = element.querySelector<HTMLElement>(".unread-messages-divider");
    const rows = [...element.querySelectorAll<HTMLElement>("[data-chat-search-message]")];
    return {
      scrollTop: Math.round(element.scrollTop),
      maxScrollTop: element.scrollHeight - element.clientHeight,
      fromEnd: Math.round(element.scrollHeight - element.clientHeight - element.scrollTop),
      viewHeight: element.clientHeight,
      newLineTop: newLine ? Math.round(newLine.getBoundingClientRect().top - top) : null,
      firstRow:
        rows.find((row) => row.getBoundingClientRect().bottom > top)?.getAttribute("data-chat-search-message") ?? null,
    };
  }, selector);
  assert.ok(position, `The chat ${selector} is missing.`);
  return position;
}

function atLatest(position: Position): void {
  assert.ok(position.maxScrollTop > position.viewHeight, "The chat is too short to show the bug.");
  assert.ok(position.fromEnd <= END_TOLERANCE, `The chat is ${position.fromEnd}px from the latest message.`);
}

function atNewLine(position: Position): void {
  assert.notEqual(position.newLineTop, null, `The NEW line is not drawn (scrollTop ${position.scrollTop}).`);
  const top = position.newLineTop ?? -1;
  assert.ok(top >= 0 && top < position.viewHeight * 0.6, `The NEW line is at ${top}px of ${position.viewHeight}px.`);
}

async function check(
  checks: Check[],
  name: string,
  run: () => Promise<Position>,
  expect: (position: Position) => void,
): Promise<void> {
  const entry: Check = { name };
  checks.push(entry);
  process.stderr.write(`${name}\n`);
  try {
    entry.position = await run();
    expect(entry.position);
  } catch (cause) {
    entry.error = `${name}: ${cause instanceof Error ? cause.message : String(cause)}`;
  }
}

async function openStory(page: Page, id: string, ready: string): Promise<void> {
  await page.goto(`${storybook}/iframe.html?id=${id}&viewMode=story`, { timeout: 240_000 });
  await page.locator(ready).first().waitFor({ timeout: 60_000 });
}

const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });

async function wheelUp(page: Page, selector = MAIN_SCROLL): Promise<Position> {
  const box = await page.locator(selector).first().boundingBox();
  assert.ok(box, "The chat has no box.");
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  const before = await settled(page, selector);
  for (let step = 0; step < 6; step += 1) {
    await page.mouse.wheel(0, -120);
    await settled(page, selector);
  }
  const after = await settled(page, selector);
  assert.ok(after.scrollTop < before.scrollTop, "The wheel did not move the chat up.");
  return after;
}

async function checkOpeningStory(page: Page, id: string): Promise<Check[]> {
  const checks: Check[] = [];
  const slow = id.includes("slow");
  const open = async (name: string): Promise<Position> => {
    await button(page, `Open ${name}`).click();
    const deliver = button(page, "Deliver the messages");
    if (slow && (await deliver.isEnabled())) {
      await settled(page);
      await deliver.click();
    }
    await page.locator("output", { hasText: "loaded" }).waitFor();
    return settled(page);
  };
  const comeBack = async (): Promise<Position> => {
    await button(page, "Go to another page").click();
    await button(page, "Come back to the chat").click();
    return settled(page);
  };
  await openStory(page, id, 'button:has-text("Open Long chat")');

  await check(checks, "first open of a long chat with pictures", () => open("Long chat"), atLatest);
  await check(checks, "open of a second chat", () => open("Other chat"), atLatest);
  await check(checks, "return to the long chat", () => open("Long chat"), atLatest);
  await check(
    checks,
    "live page after the saved page",
    async () => {
      await button(page, "Deliver the live page").click();
      return settled(page);
    },
    atLatest,
  );
  await check(checks, "come back from another page", comeBack, atLatest);
  await check(checks, "first open of a long chat with unread messages", () => open("Unread chat"), atNewLine);
  await check(checks, "first open of a short chat with unread messages", () => open("Short unread chat"), atNewLine);
  await check(checks, "return to the long chat with unread messages", () => open("Unread chat"), atNewLine);
  await check(checks, "come back to the chat with unread messages", comeBack, atNewLine);

  let held: Position | undefined;
  await check(
    checks,
    "the reader scrolls up from the NEW line",
    async () => {
      held = await wheelUp(page);
      return held;
    },
    () => undefined,
  );
  await check(
    checks,
    "the place stays after the reader scrolled",
    async () => {
      await button(page, "Deliver the live page").click();
      return settled(page);
    },
    (position) => assert.ok(held && Math.abs(position.scrollTop - held.scrollTop) <= END_TOLERANCE, "The chat moved."),
  );

  await check(
    checks,
    `${FAST_SWITCHES} fast switches between 2 chats`,
    async () => {
      for (let turn = 0; turn < FAST_SWITCHES; turn += 1)
        await button(page, turn % 2 ? "Open Long chat" : "Open Other chat").click();
      return settled(page);
    },
    atLatest,
  );
  for (let turn = 0; turn < 6; turn += 1)
    await check(
      checks,
      `switch ${turn + 1} after the fast switches`,
      () => open(turn % 2 ? "Long chat" : "Other chat"),
      atLatest,
    );
  for (let turn = 0; turn < 4; turn += 1)
    await check(
      checks,
      `first open ${turn + 1} after the app forgot the chats`,
      async () => {
        await button(page, "Forget the chats").click();
        return open(turn % 2 ? "Long chat" : "Unread chat");
      },
      turn % 2 ? atLatest : atNewLine,
    );
  for (const [where, deliver] of [
    ["the open window", "Deliver a message"],
    ["a window in the background", "Deliver a message in the background"],
  ] as const)
    await check(
      checks,
      `${NEW_MESSAGES} new messages after a small chat opened at the NEW line in ${where}`,
      async () => {
        await button(page, "Forget the chats").click();
        await open("Small unread chat");
        await button(page, "Read the chat").click();
        for (let count = 0; count < NEW_MESSAGES; count += 1) await button(page, deliver).click();
        return settled(page);
      },
      atLatest,
    );
  return checks;
}

async function openAppStory(page: Page, id: string): Promise<void> {
  await openStory(page, id, MAIN_SCROLL);
  await page.locator(`${MAIN_SCROLL} [data-chat-search-message]`).first().waitFor();
}

const agentRow = (page: Page, agentId: string) => page.locator(`[data-chat-id="${agentId}"] .agent-row`).first();

async function setWindowHidden(page: Page, hidden: boolean): Promise<void> {
  await page.evaluate((isHidden) => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => isHidden });
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => (isHidden ? "hidden" : "visible"),
    });
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event(isHidden ? "blur" : "focus"));
  }, hidden);
}

async function checkAppStory(page: Page, id: string, unread: boolean): Promise<Check[]> {
  const checks: Check[] = [];
  const expected = unread ? atNewLine : atLatest;
  await openAppStory(page, id);
  await check(checks, "the app opens the chat", () => settled(page), expected);
  await check(
    checks,
    "the page loads again",
    async () => {
      await page.reload({ timeout: 240_000 });
      await page.locator(`${MAIN_SCROLL} [data-chat-search-message]`).first().waitFor({ timeout: 60_000 });
      return settled(page);
    },
    expected,
  );
  const afterVisit = atLatest;
  await check(
    checks,
    "switch to another agent and back",
    async () => {
      await agentRow(page, "research").click();
      await settled(page);
      await agentRow(page, "chief").click();
      await page.locator(`${MAIN_SCROLL} [data-chat-search-message^="long-chat-"]`).first().waitFor();
      return settled(page);
    },
    afterVisit,
  );
  await check(
    checks,
    "switch to another agent and back while the window is hidden",
    async () => {
      await agentRow(page, "research").click();
      await settled(page);
      await setWindowHidden(page, true);
      await agentRow(page, "chief").click();
      await setWindowHidden(page, false);
      await page.locator(`${MAIN_SCROLL} [data-chat-search-message^="long-chat-"]`).first().waitFor();
      return settled(page);
    },
    afterVisit,
  );
  if (unread) return checks;

  const threadTab = page.getByRole("tab", { name: "Long plan review" }).first();
  await check(
    checks,
    "a long thread opens",
    async () => {
      await threadTab.click();
      await page.locator(THREAD_SCROLL).waitFor();
      return settled(page, THREAD_SCROLL);
    },
    atLatest,
  );
  await check(
    checks,
    "the main chat after the thread closes",
    async () => {
      await page.locator(".conversation-title").first().click();
      await page.locator(THREAD_SCROLL).waitFor({ state: "detached" });
      return settled(page);
    },
    atLatest,
  );
  let reading: Position | undefined;
  await check(
    checks,
    "the reader scrolls up in the main chat",
    async () => {
      reading = await wheelUp(page);
      return reading;
    },
    () => undefined,
  );
  await check(
    checks,
    "the main chat keeps the place after a thread opened and closed",
    async () => {
      await threadTab.click();
      await page.locator(THREAD_SCROLL).waitFor();
      await settled(page, THREAD_SCROLL);
      await page.locator(".conversation-title").first().click();
      await page.locator(THREAD_SCROLL).waitFor({ state: "detached" });
      return settled(page);
    },
    (position) => {
      assert.ok(position.scrollTop > position.viewHeight / 2, `The chat is at the top (${position.scrollTop}px).`);
      assert.ok(reading && position.firstRow === reading.firstRow, "The main chat lost its place.");
    },
  );
  return checks;
}

const OPENING_STORIES = [
  "conversation-chat-opening--agent-chats",
  "conversation-chat-opening--agent-chats-on-slow-host",
  "conversation-chat-opening--group-chats",
  "conversation-chat-opening--group-chats-on-slow-host",
];
const APP_STORIES = [
  { id: "conversation-agent-threads--long-chat-with-long-thread", unread: false },
  { id: "conversation-agent-threads--long-unread-chat", unread: true },
];
const wanted = (id: string) => !filters || filters.some((filter) => id.includes(filter));

mkdirSync(OUT, { recursive: true });
const browser = await webkit.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 860 } });
  await page.route("**/*chat-opening=*", async (route) => {
    await new Promise((done) => setTimeout(done, PICTURE_DELAY_MS));
    await route.continue();
  });
  for (const id of OPENING_STORIES.filter(wanted)) report.stories[id] = await checkOpeningStory(page, id);
  for (const story of APP_STORIES.filter((candidate) => wanted(candidate.id)))
    report.stories[story.id] = await checkAppStory(page, story.id, story.unread);
  const failures = Object.entries(report.stories).flatMap(([id, checks]) =>
    checks.flatMap((entry) => (entry.error ? [`${id}: ${entry.error}`] : [])),
  );
  report.passed = failures.length === 0 && Object.keys(report.stories).length > 0;
  assert.equal(failures.length, 0, failures.join("\n"));
} finally {
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  process.stdout.write(
    `${JSON.stringify({ passed: report.passed, checks: Object.values(report.stories).flat().length })}\n`,
  );
  await browser.close();
}
