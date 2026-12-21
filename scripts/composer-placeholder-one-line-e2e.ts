import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { chromium, type Page } from "playwright-core";

// Each message box keeps its placeholder on one line, in all places and down to the narrowest dock width.
// A long placeholder ends with an ellipsis; the full text stays the accessible name. Long typed text still wraps.

const OUT = resolve(import.meta.dirname, "../.codebot-build/composer-placeholder-one-line-e2e");
const storybook = process.argv.find((arg) => arg.startsWith("--storybook="))?.slice("--storybook=".length);
if (!storybook) throw new Error("Pass --storybook=<url> with the URL that `bun run storybook` reports.");

interface Check {
  name: string;
  passed: boolean;
  detail?: string;
}

interface Place {
  name: string;
  story: string;
  viewport: number;
  open?: (page: Page) => Promise<void>;
  /** The element whose width the check changes to put the message box in a narrow place. */
  box: string;
}

const checks: Check[] = [];

function check(name: string, passed: boolean, detail?: string): void {
  checks.push({ name, passed, ...(detail ? { detail } : {}) });
  process.stdout.write(`${passed ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}\n`);
}

const WIDTHS = [380, 300, 240, 180];
const LONG_NAME = "Message Alexandra Christensen-Williams in this thread";
const LONG_WORD = "Nachrichtenübermittlungseinstellungsassistent";

const PLACES: Place[] = [
  {
    name: "dock thread chat",
    story: "agents-agent-dock--thread-chat",
    viewport: 900,
    open: (page) => page.getByRole("button", { name: "Chat with Design Review" }).click(),
    box: ".agent-dock-panel",
  },
  { name: "main chat", story: "conversation-conversation--seven-queued-messages", viewport: 1100, box: ".composer" },
  { name: "thread view", story: "conversation-agent-threads--side-thread", viewport: 1500, box: ".composer" },
  { name: "side question", story: "conversation-sidequestionpanel--empty", viewport: 900, box: ".composer" },
  { name: "task", story: "tasks-tasks-page--default", viewport: 1100, box: ".composer" },
  { name: "group chat", story: "conversation-channel--several-authors", viewport: 1100, box: ".composer" },
];

/** Puts the message box of the place into a box of `width` pixels. */
async function narrow(page: Page, selector: string, width: number): Promise<void> {
  await page.evaluate(
    ({ selector, width }) => {
      const placeholder = document.querySelector(".composer-editor-placeholder, .direct-composer textarea");
      const box = placeholder?.closest(selector);
      if (!(box instanceof HTMLElement)) throw new Error(`No ${selector} around the message box`);
      Object.assign(box.style, { width: `${width}px`, minWidth: "0", maxWidth: `${width}px`, flex: "none" });
    },
    { selector, width },
  );
  await settled(page);
}

/** Waits until the open and resize animations end, so that the measures and pictures show the final layout. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(async () => {
    const ending = document
      .getAnimations()
      .filter((animation) => Number.isFinite(Number(animation.effect?.getComputedTiming().endTime)));
    await Promise.all(ending.map((animation) => animation.finished.catch(() => undefined)));
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  });
}

/** Measures the shown placeholder of a rich message box. */
function measureEditorPlaceholder(page: Page, text: string | null) {
  return page.evaluate((text) => {
    const placeholder = document.querySelector(".composer-editor-placeholder");
    const root = placeholder?.closest(".composer-editor-root");
    if (!(placeholder instanceof HTMLElement) || !(root instanceof HTMLElement)) return null;
    if (text !== null) placeholder.textContent = text;
    const own = placeholder.getBoundingClientRect();
    const box = root.getBoundingClientRect();
    const lineHeight = Number.parseFloat(getComputedStyle(placeholder).lineHeight);
    const surface = root.querySelector(".composer-editor-surface");
    return {
      text: placeholder.textContent ?? "",
      label: surface?.getAttribute("aria-label") ?? "",
      oneLine: own.height <= lineHeight + 1,
      inside: own.right <= box.right + 0.5 && own.bottom <= box.bottom + 0.5 && own.left >= box.left - 0.5,
      detail: `height ${own.height}, line ${lineHeight}, right ${Math.round(own.right)}/${Math.round(box.right)}, bottom ${Math.round(own.bottom)}/${Math.round(box.bottom)}`,
    };
  }, text);
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 900 } });
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  const go = async (story: string, width: number) => {
    await page.setViewportSize({ width, height: 900 });
    await page.goto(`${storybook}/iframe.html?id=${story}&viewMode=story`, { timeout: 180_000 });
    await page.locator(".composer-editor-surface, .direct-composer textarea, .agent-dock").first().waitFor({
      timeout: 180_000,
    });
  };

  for (const place of PLACES) {
    for (const width of WIDTHS) {
      await go(place.story, place.viewport);
      await place.open?.(page);
      await page.locator(".composer-editor-placeholder").first().waitFor({ timeout: 30_000 });
      await narrow(page, place.box, width);
      const own = await measureEditorPlaceholder(page, null);
      if (!own) {
        check(`${place.name} at ${width}px shows a placeholder`, false);
        continue;
      }
      check(`${place.name} at ${width}px: "${own.text}" stays on one line`, own.oneLine && own.inside, own.detail);
      if (width === 300) await page.screenshot({ path: resolve(OUT, `${place.name.replaceAll(" ", "-")}-300.png`) });
      for (const text of [LONG_NAME, LONG_WORD]) {
        const long = await measureEditorPlaceholder(page, text);
        check(
          `${place.name} at ${width}px: a long text "${text.slice(0, 20)}…" stays on one line`,
          Boolean(long?.oneLine && long.inside),
          long?.detail,
        );
      }
    }
  }

  await go("agents-agent-dock--thread-chat", 900);
  await page.getByRole("button", { name: "Chat with Design Review" }).click();
  await page.locator(".composer-editor-placeholder").waitFor();
  await narrow(page, ".agent-dock-panel", 300);
  const dock = await measureEditorPlaceholder(page, null);
  check(
    "the dock thread chat keeps the full text as the accessible name",
    dock?.label === "Message Design Review in this thread",
    dock?.label,
  );
  await page.screenshot({ path: resolve(OUT, "dock-thread-300.png") });

  const surface = page.locator(".composer-editor-surface").first();
  const emptyHeight = (await surface.boundingBox())?.height ?? 0;
  await surface.click();
  await page.keyboard.type(
    "This is a long message that I type in the narrow dock so that it must wrap onto more than one line.",
  );
  const typed = await surface.evaluate((element) => ({
    height: element.getBoundingClientRect().height,
    wraps: element.scrollWidth <= element.clientWidth + 1,
  }));
  await settled(page);
  check("long typed text wraps", typed.wraps);
  check(
    "the message box grows for long typed text",
    typed.height > emptyHeight + 10,
    `${emptyHeight} -> ${typed.height}`,
  );
  await page.screenshot({ path: resolve(OUT, "dock-thread-typed-300.png") });

  for (const width of WIDTHS) {
    await go("team-directconversation--conversation", 1100);
    await narrow(page, ".direct-composer", width);
    for (const text of [null, "Message Alexandra Christensen-Williams", LONG_WORD]) {
      const result = await page.evaluate((text) => {
        const area = document.querySelector(".direct-composer textarea");
        if (!(area instanceof HTMLTextAreaElement)) return null;
        if (text !== null) area.placeholder = text;
        return { text: area.placeholder, height: area.scrollHeight, client: area.clientHeight };
      }, text);
      check(
        `person chat at ${width}px: "${result?.text.slice(0, 24)}" stays on one line`,
        Boolean(result && result.height <= result.client),
        result ? `scroll height ${result.height}, box ${result.client}` : "no message box",
      );
    }
    if (width === 180) await page.locator(".direct-composer").screenshot({ path: resolve(OUT, "person-chat-180.png") });
  }
  const area = page.locator(".direct-composer textarea");
  await area.fill("This is a long message that I type in the narrow person chat so that it must wrap onto more lines.");
  await settled(page);
  // This box does not grow: it keeps one row and scrolls, so the text must wrap into more lines than one.
  const areaTyped = await area.evaluate((element) => ({
    wraps: element.scrollWidth <= element.clientWidth + 1,
    lines: element.scrollHeight > element.clientHeight + 10,
  }));
  check("long typed text wraps in the person chat", areaTyped.wraps && areaTyped.lines);
  await page.locator(".direct-composer").screenshot({ path: resolve(OUT, "person-chat-typed-180.png") });
  check("the page has no errors", pageErrors.length === 0, pageErrors.join("; "));
} finally {
  await browser.close();
  const passed = checks.length > 0 && checks.every((entry) => entry.passed);
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify({ passed, checks }, null, 2)}\n`);
  if (!passed) process.exitCode = 1;
}
