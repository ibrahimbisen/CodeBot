import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import solidPlugin from "@solidjs/vite-plugin";
import { type Page, webkit } from "playwright-core";
import { build } from "vite";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = resolve(ROOT, ".codebot-build/clipboard-e2e");
const PAGE_URL = "http://localhost:6199/";
const COMPOSER = ".composer-wrap .composer-editor-surface";
const COPY_FAILED = "Could not copy the text.";
const PASTE_EMPTY = "The clipboard has no text, picture or file that you can paste here.";

interface Check {
  name: string;
  error?: string;
}

interface ClipboardTest {
  refuse: boolean;
  native: boolean;
  written: string[];
}

declare global {
  interface Window {
    clipboardTest: ClipboardTest;
    __codebotWriteClipboard?: (text: string) => Promise<unknown>;
    copyForTest: (text: string) => Promise<boolean>;
    pastedFiles: string[];
  }
}

const checks: Check[] = [];

async function check(name: string, run: () => Promise<void>): Promise<void> {
  const entry: Check = { name };
  checks.push(entry);
  try {
    await run();
  } catch (cause) {
    entry.error = cause instanceof Error ? cause.message : String(cause);
  }
  process.stderr.write(`${entry.error ? "FAIL" : "ok"} ${name}${entry.error ? `: ${entry.error}` : ""}\n`);
}

interface Pasted {
  text?: string;
  html?: string;
  picture?: boolean;
}

async function paste(page: Page, target: string, content: Pasted): Promise<void> {
  await page.evaluate(
    ([selector, data]) => {
      const clipboard = new DataTransfer();
      if (data.text !== undefined) clipboard.setData("text/plain", data.text);
      if (data.html !== undefined) clipboard.setData("text/html", data.html);
      const files = data.picture ? [new File([new Uint8Array([1])], "image.png", { type: "image/png" })] : [];
      Object.defineProperty(clipboard, "files", { value: files });
      const event = new ClipboardEvent("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(event, "clipboardData", { value: clipboard });
      document.querySelector(selector)?.dispatchEvent(event);
    },
    [target, content] as const,
  );
}

const composerText = (page: Page) => page.locator(COMPOSER).first().innerText();

async function clearComposer(page: Page): Promise<void> {
  await page.locator(COMPOSER).first().fill("");
}

async function pageScript(): Promise<string> {
  const result = await build({
    configFile: false,
    root: ROOT,
    logLevel: "error",
    plugins: [solidPlugin({ performanceTracks: false })],
    resolve: { dedupe: ["solid-js", "@solidjs/web"] },
    define: { __CODEBOT_PERF_PROBES__: "false", "process.env.NODE_ENV": '"production"' },
    build: {
      write: false,
      minify: false,
      cssCodeSplit: false,
      rollupOptions: {
        input: resolve(ROOT, "scripts/clipboard-e2e/page.tsx"),
        output: { codeSplitting: false, format: "es" },
      },
    },
  });
  const outputs = (Array.isArray(result) ? result : [result]).flatMap((entry) =>
    "output" in entry ? entry.output : [],
  );
  const entry = outputs.find((output) => output.type === "chunk" && output.isEntry);
  assert.ok(entry?.type === "chunk", "The test page has no script.");
  return entry.code;
}

async function openChat(page: Page): Promise<void> {
  const script = await pageScript();
  await page.route(`${PAGE_URL}**`, async (route) => {
    const isScript = route.request().url().endsWith("/page.js");
    await route.fulfill({
      contentType: isScript ? "text/javascript; charset=utf-8" : "text/html; charset=utf-8",
      body: isScript
        ? script
        : '<!doctype html><html><head><style>.composer-editor-surface{white-space:pre-wrap}</style></head><body><div id="root"></div><script type="module" src="/page.js"></script></body></html>',
    });
  });
  await page.goto(PAGE_URL);
  await page.locator(COMPOSER).waitFor({ timeout: 60_000 });
}

async function selectWords(page: Page): Promise<string> {
  return page.evaluate(async () => {
    const message = [...document.querySelectorAll(".message-entry [data-selection-message-id]")].find(
      (element) => (element.textContent ?? "").trim().length > 40,
    );
    const walker = document.createTreeWalker(message ?? document.body, NodeFilter.SHOW_TEXT);
    let text = walker.nextNode();
    while (text && (text.textContent ?? "").trim().length < 20) text = walker.nextNode();
    if (!text) throw new Error("No message text.");
    const changed = new Promise((done) => document.addEventListener("selectionchange", done, { once: true }));
    document.getSelection()?.setBaseAndExtent(text, 3, text, 15);
    await changed;
    return document.getSelection()?.toString() ?? "";
  });
}

async function renderAgain(page: Page): Promise<string> {
  return page.evaluate(async () => {
    const node = document.getSelection()?.anchorNode;
    const parent = node?.parentElement;
    if (!(node instanceof Text) || !parent) throw new Error("No selection.");
    const text = node.textContent ?? "";
    node.replaceWith(document.createTextNode(text.slice(0, 8)), document.createTextNode(`${text.slice(8)} and more`));
    await Promise.resolve();
    return document.getSelection()?.toString() ?? "";
  });
}

mkdirSync(OUT, { recursive: true });
const browser = await webkit.launch({ headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 860 } });
  page.on("pageerror", (error) => process.stderr.write(`page error: ${error.message}\n${error.stack ?? ""}\n`));
  await page.addInitScript(() => {
    const state: ClipboardTest = { refuse: false, native: false, written: [] };
    window.clipboardTest = state;
    const writeText = async (text: string) => {
      if (state.refuse) throw new DOMException("refused", "NotAllowedError");
      state.written.push(text);
    };
    Object.defineProperty(navigator, "clipboard", { value: { writeText, write: async () => writeText("") } });
    const execute = document.execCommand.bind(document);
    document.execCommand = (command, ...rest) =>
      /^(copy|cut|paste)$/iu.test(command) ? false : execute(command, ...rest);
    Object.assign(window, {
      __codebotWriteClipboard: async (text: string) => {
        if (state.native) state.written.push(`native:${text}`);
        return state.native;
      },
    });
  });
  const clipboardState = (values: { refuse: boolean; native: boolean }) =>
    page.evaluate((next) => Object.assign(window.clipboardTest, next, { written: [] }), values);
  const written = () => page.evaluate(() => window.clipboardTest.written);

  await openChat(page);

  await check("cells with a picture of them paste as text", async () => {
    await paste(page, COMPOSER, { text: "A1\tB1", html: "<table><tr><td>A1<td>B1</table>", picture: true });
    assert.match(await composerText(page), /A1\s+B1/u);
    await clearComposer(page);
  });
  await check("a picture alone pastes as a file", async () => {
    await paste(page, COMPOSER, { picture: true });
    assert.deepEqual(await page.evaluate(() => window.pastedFiles), ["image.png"]);
  });
  await check("a page copy with HTML only pastes as text", async () => {
    await paste(page, COMPOSER, { html: "<p>first</p><p>second</p>" });
    assert.match(await composerText(page), /first\n+second/u);
    await clearComposer(page);
  });
  await check("an empty paste says so", async () => {
    await paste(page, COMPOSER, {});
    await page.getByText(PASTE_EMPTY).first().waitFor({ timeout: 5_000 });
  });
  await check("a paste with no field in focus goes to the message box", async () => {
    await page.evaluate(() => document.activeElement instanceof HTMLElement && document.activeElement.blur());
    await paste(page, "body", { text: "from the page" });
    assert.match(await composerText(page), /from the page/u);
    await clearComposer(page);
  });
  await check("a paste in another field stays there", async () => {
    await page.evaluate(() => {
      const field = Object.assign(document.createElement("input"), { id: "other-field" });
      document.body.append(field);
      field.focus();
    });
    await paste(page, "#other-field", { text: "not for the chat" });
    assert.doesNotMatch(await composerText(page), /not for the chat/u);
    await page.evaluate(() => document.querySelector("#other-field")?.remove());
  });
  await check("a selection stays when its message renders again", async () => {
    const before = await selectWords(page);
    assert.ok(before.length > 5);
    assert.equal(await renderAgain(page), before);
  });
  await check("Control and a click keep the selected text and its toolbar", async () => {
    const box = await page.evaluate(() => {
      const range = document.getSelection()?.getRangeAt(0);
      const rect = range?.getBoundingClientRect();
      window.dispatchEvent(new PointerEvent("pointerup", { button: 0 }));
      return rect ? { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 } : null;
    });
    assert.ok(box);
    await page.locator(".selection-actions-bar").waitFor({ timeout: 5_000 });
    const kept = await page.evaluate(({ x, y }) => {
      const press = { button: 0, ctrlKey: true, bubbles: true, clientX: x, clientY: y };
      document.elementFromPoint(x, y)?.dispatchEvent(new PointerEvent("pointerdown", press));
      return document.getSelection()?.toString() ?? "";
    }, box);
    assert.ok(kept.length > 5, "The selection is gone.");
  });
  await check("a copy with the caret in the toolbar field gives the marked text", async () => {
    const result = await page.evaluate(() => {
      const field = document.querySelector<HTMLInputElement>(".selection-actions-bar input");
      const data = new DataTransfer();
      const allowed = new Event("beforecopy", { bubbles: true, cancelable: true });
      const event = new ClipboardEvent("copy", { bubbles: true, cancelable: true });
      Object.defineProperty(event, "clipboardData", { value: data });
      field?.dispatchEvent(allowed);
      field?.dispatchEvent(event);
      return { allowed: allowed.defaultPrevented, text: data.getData("text/plain") };
    });
    assert.ok(result.allowed && result.text.length > 5, JSON.stringify(result));
  });

  const copy = (text: string) => page.evaluate((value) => window.copyForTest(value), text);
  await check("a copy that the web view refuses goes through the app", async () => {
    await clipboardState({ refuse: true, native: true });
    assert.equal(await copy("late text"), true);
    assert.deepEqual(await written(), ["native:late text"]);
  });
  await check("a copy that fails everywhere shows an error", async () => {
    await clipboardState({ refuse: true, native: false });
    assert.equal(await copy("lost text"), false);
    await page.getByText(COPY_FAILED).first().waitFor({ timeout: 5_000 });
  });
  await check("the script of the shell hands the text to the app", async () => {
    const shell = await browser.newPage();
    await shell.addInitScript(() => {
      Object.assign(window, {
        __TAURI_INTERNALS__: {
          invoke: async (_command: string, input: { args: { kind: string; text?: string }[] }) => {
            const call = input.args[0];
            return call?.kind === "write-text" && call.text === "ü text";
          },
        },
      });
    });
    const script = readFileSync(resolve(ROOT, "crates/tauri-shell/src/features/app_input.js"), "utf8");
    await shell.addInitScript(script.replace("__CODEBOT_MAC__", "true").replace("__CODEBOT_REPORTS_INPUT__", "false"));
    await shell.goto("about:blank");
    assert.equal(await shell.evaluate(() => window.__codebotWriteClipboard?.("ü text")), true);
    await shell.close();
  });
  const failures = checks.filter((entry) => entry.error);
  assert.equal(failures.length, 0, failures.map((entry) => `${entry.name}: ${entry.error}`).join("\n"));
} finally {
  const passed = checks.length > 0 && checks.every((entry) => !entry.error);
  writeFileSync(resolve(OUT, "report.json"), `${JSON.stringify({ engine: "webkit", passed, checks }, null, 2)}\n`);
  process.stdout.write(`${JSON.stringify({ passed, checks: checks.length })}\n`);
  await browser.close();
}
