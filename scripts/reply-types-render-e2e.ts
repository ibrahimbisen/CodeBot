import { existsSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { chromium, type Frame, type Page } from "playwright-core";

const OUT = resolve(import.meta.dirname, "../.codebot-build/reply-types");
const BASE = process.env.CODEBOT_STORYBOOK_URL ?? "http://127.0.0.1:6006";
const BROWSERS = [
  process.env.CODEBOT_E2E_CHROME,
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
  "/Applications/Chromium.app/Contents/MacOS/Chromium",
].filter((path): path is string => Boolean(path));
const ALL_STORIES = [
  "all-reply-types",
  "all-reply-types+steps",
  "pending-confirm",
  "pending-api-key",
  "pending-questions",
  ...Array.from({ length: 8 }, (_, stage) => `streaming-stages&args=stage:${stage}`),
];
const STORY_FILTER = process.env.CODEBOT_REPLY_TYPES_STORIES?.split(",").filter(Boolean);
const STORIES = STORY_FILTER
  ? ALL_STORIES.filter((story) => STORY_FILTER.some((part) => story.startsWith(part)))
  : ALL_STORIES;
const SCHEMES = ["light", "dark"] as const;
const ZOOMS = [1, 0.9] as const;
const WIDTH = 1200;
const HEIGHT = 900;

interface RunResult {
  story: string;
  scheme: string;
  zoom: number;
  problems: string[];
  console: string[];
  screenshots: string[];
}

const ignoredConsole = [
  /\[vite\]/u,
  /Download the Solid/u,
  /storybook/iu,
  /\[STRICT_READ_UNTRACKED\]/u,
  /\[ASYNC_OUTSIDE_LOADING_BOUNDARY\]/u,
  /Blocked script execution in 'about:srcdoc' because the document's frame is sandboxed/u,
  /Loading the image '[^']*\/x' violates the following Content Security Policy directive: "img-src data:"/u,
  /Failed to load resource: the server responded with a status of 404/u,
  /Failed to load resource: net::ERR_NAME_NOT_RESOLVED/u,
];

function slug(value: string): string {
  return value.replace(/[^a-z0-9]+/giu, "-").replace(/^-|-$/gu, "");
}

async function openStory(page: Page, url: string): Promise<void> {
  for (let attempt = 1; ; attempt += 1) {
    try {
      await page.goto(url);
      await page.waitForSelector("#storybook-root > *", { timeout: 30_000 });
      return;
    } catch (error) {
      if (attempt >= 4) throw error;
      await page.waitForTimeout(2_000);
    }
  }
}

async function settle(page: Page) {
  await page.waitForLoadState("networkidle").catch(() => undefined);
  await page.waitForTimeout(800);
}

async function frameProblems(page: Page): Promise<string[]> {
  const problems: string[] = [];
  for (const frame of page.frames()) {
    if (frame === page.mainFrame()) continue;
    const text = await frameText(frame);
    if (text.includes("SCRIPT RAN"))
      problems.push(`script ran inside a chat HTML preview (${frame.url().slice(0, 80)})`);
    const handler = await frame.evaluate(() => document.body?.dataset.inlineHandlerRan).catch(() => undefined);
    if (handler) problems.push("inline event handler ran inside a chat HTML preview");
  }
  return problems;
}

async function frameText(frame: Frame): Promise<string> {
  return frame.evaluate(() => document.body?.innerText ?? "").catch(() => "");
}

async function pageProblems(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const problems: string[] = [];
    const root = document.querySelector("#storybook-root");
    if (!root || (root.textContent ?? "").trim().length === 0) problems.push("blank story");
    const storyError = document.querySelector(".sb-show-errordisplay #error-message");
    if (storyError?.textContent) problems.push(`story error: ${storyError.textContent.slice(0, 300)}`);
    for (const row of document.querySelectorAll(".chat-row-unavailable")) {
      const article = row.closest("[data-chat-search-message]");
      problems.push(`row error boundary: ${article?.getAttribute("data-chat-search-message") ?? "unknown row"}`);
    }
    const text = document.body.innerText;
    if (/no port/iu.test(text)) problems.push("'no port' text shown");
    if (/\[object Object\]|undefined\b(?!\w)/u.test(text) && /\[object Object\]/u.test(text))
      problems.push("[object Object] shown");
    const scroll = document.querySelector(".conversation-scroll");
    for (const element of document.querySelectorAll<HTMLElement>(".message-row, .message-bubble, article")) {
      const box = element.getBoundingClientRect();
      if (
        scroll &&
        box.width > 0 &&
        element.scrollWidth > element.clientWidth + 2 &&
        getComputedStyle(element).overflowX === "visible"
      )
        problems.push(`horizontal overflow in ${element.className.toString().slice(0, 60)}`);
    }
    return [...new Set(problems)];
  });
}

async function scrollThrough(page: Page, prefix: string): Promise<string[]> {
  const shots: string[] = [];
  const scrollable = await page.$(".conversation-scroll");
  const box = await scrollable?.boundingBox();
  if (!scrollable || !box) {
    const path = `${prefix}-00.png`;
    await page.screenshot({ path });
    return [path];
  }
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  for (let index = 0; index < 80; index += 1) {
    const path = `${prefix}-${String(index).padStart(2, "0")}.png`;
    await page.screenshot({ path });
    shots.push(path);
    const before = await scrollable.evaluate((element) => element.scrollTop);
    if (before <= 0) break;
    for (let step = 0; step < 5; step += 1) {
      await page.mouse.wheel(0, -box.height * 0.16);
      await page.waitForTimeout(120);
    }
    await page.waitForTimeout(500);
    const after = await scrollable.evaluate((element) => element.scrollTop);
    if (after > before + 2) {
      shots.push(`JUMP ${Math.round(before)} -> ${Math.round(after)}`);
      break;
    }
    if (after === before) break;
  }
  return shots;
}

async function run(): Promise<void> {
  const executablePath = BROWSERS.find((path) => existsSync(path));
  if (!executablePath) throw new Error("No Chromium browser found. Set CODEBOT_E2E_CHROME.");
  await mkdir(OUT, { recursive: true });
  const browser = await chromium.launch({ executablePath, headless: true });
  const results: RunResult[] = [];
  try {
    for (const story of STORIES) {
      for (const scheme of SCHEMES) {
        for (const zoom of ZOOMS) {
          const context = await browser.newContext({
            viewport: { width: Math.round(WIDTH / zoom), height: Math.round(HEIGHT / zoom) },
            deviceScaleFactor: 2 * zoom,
          });
          const page = await context.newPage();
          const [storyId = story, flag] = story.split("+");
          if (flag === "steps")
            await page.addInitScript(() => {
              try {
                window.localStorage.setItem("codebot:show-agent-steps", "true");
              } catch {}
            });
          const consoleLines: string[] = [];
          page.on("console", (message) => {
            if (message.type() !== "error" && message.type() !== "warning") return;
            const text = message.text();
            if (ignoredConsole.some((pattern) => pattern.test(text))) return;
            consoleLines.push(`${message.type()}: ${text.slice(0, 500)}`);
          });
          page.on("pageerror", (error) => consoleLines.push(`pageerror: ${error.message.slice(0, 500)}`));
          page.on("requestfailed", (request) => {
            const url = request.url();
            if (/invalid\.example\.invalid|\/__codebot\/missing\/|\/x$/u.test(url)) return;
            consoleLines.push(`requestfailed: ${url.slice(0, 200)} ${request.failure()?.errorText ?? ""}`);
          });
          const id = `conversation-reply-types--${storyId}`;
          await openStory(page, `${BASE}/iframe.html?id=${id}&viewMode=story&globals=colorScheme:${scheme}`);
          await settle(page);
          const prefix = resolve(OUT, `${slug(story)}-${scheme}-${Math.round(zoom * 100)}`);
          const scrolled = await scrollThrough(page, prefix);
          const screenshots = scrolled.filter((entry) => !entry.startsWith("JUMP"));
          const problems = [
            ...scrolled.filter((entry) => entry.startsWith("JUMP")).map((entry) => `scroll ${entry}`),
            ...(await pageProblems(page)),
            ...(await frameProblems(page)),
          ];
          results.push({ story, scheme, zoom, problems, console: consoleLines, screenshots });
          process.stdout.write(
            `${story} ${scheme} ${zoom * 100}%: ${problems.length} problems, ${consoleLines.length} console\n`,
          );
          await context.close();
        }
      }
    }
  } finally {
    await browser.close();
  }
  const report = {
    base: BASE,
    browser: executablePath,
    at: new Date().toISOString(),
    passed: results.every((result) => result.problems.length === 0 && result.console.length === 0),
    results,
  };
  await writeFile(resolve(OUT, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  process.stdout.write(`report: ${resolve(OUT, "report.json")} passed=${report.passed}\n`);
  if (!report.passed) process.exitCode = 1;
}

await run();
