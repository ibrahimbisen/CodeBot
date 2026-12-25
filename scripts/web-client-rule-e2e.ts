// The page rule of the web client in a real browser without a window: `/app` runs only the files of the site. The test opens
// the workspace with made-up data and shows files, code, a page of an agent and a backdrop. The rule must stop nothing
// there. Then the page tries to run code in every way that the test of the desktop window knows. None may work.
//
//   bun scripts/web-client-rule-e2e.ts [--browser=chromium|firefox|webkit] [--browser-executable=<path>]
//   bun scripts/web-client-rule-e2e.ts --site    also the built site: its real headers, the sign-in page, and the way from
//                                                the first page to the web client (`.github/workflows/web-client-rule.yml`
//                                                shows the build)
//
// WebKit gets a profile on the disk: without one it saves no file in its database, so no page can go behind the chat.

import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import solidPlugin from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { type BrowserType, chromium, type Frame, firefox, type Page, webkit } from "playwright-core";
import { build } from "vite";
import {
  WEB_CLIENT_FRAME_PATH,
  WEB_CLIENT_START_SCRIPT,
  webClientFrameResponse,
  webClientHeaders,
} from "../apps/auth-api/src/lib/web-client-csp";
import { Checks, freePort } from "./account-e2e-support";
import { ATTEMPTS, attemptSource, MARK, PICTURE, pdf, sound } from "./page-rule-support";
import { releaseSolidRefs } from "./solid-ref-vite-plugin";

const { values: options } = parseArgs({
  options: {
    site: { type: "boolean", default: false },
    browser: { type: "string", default: "chromium" },
    "browser-executable": { type: "string" },
  },
});
const BROWSERS: Record<string, BrowserType> = { chromium, firefox, webkit };
const asked = BROWSERS[options.browser];
if (!asked) throw new Error("--browser takes chromium, firefox or webkit.");
const engine: BrowserType = asked;

const ROOT = resolve(import.meta.dirname, "..");
const NAME = `web-client-rule-${options.browser}`;
const OUT = join(ROOT, ".codebot-build", NAME);
const PAGE = "/rule-page/";
const SIGNAL = "ws://127.0.0.1:8081/v1/signal";
const SIGNED_OUT = JSON.stringify({ error: { code: "sign_in_required", message: "Sign in is required." } });
const TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".css": "text/css",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
};
const AGENT_PAGE = `<!doctype html><title>Page</title><style>body{color:var(--foreground)}</style>
<h1 onclick="this.textContent='clicked'">Page of an agent</h1><p>waits</p><div style="height:20px"></div>
<script>document.querySelector("p").textContent = "the script of the page runs"</script>`;
const FILES = [
  { name: "picture.png", mimeType: "image/png", body: PICTURE },
  { name: "sound.wav", mimeType: "audio/wav", body: sound() },
  { name: "paper.pdf", mimeType: "application/pdf", body: pdf("Page of a PDF file") },
  { name: "page.html", mimeType: "text/html", body: Buffer.from(AGENT_PAGE) },
  { name: "visual.html", mimeType: "text/html", body: Buffer.from(AGENT_PAGE) },
  { name: "code.ts", mimeType: "text/plain", body: Buffer.from("export const answer: number = 42;\n") },
].map(({ name, mimeType, body }) => ({ name, mimeType, base64: body.toString("base64") }));

const checks = new Checks();
mkdirSync(OUT, { recursive: true });

async function listen(server: Server): Promise<string> {
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const address = server.address();
  return `http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}`;
}

/** The built site, as `vite preview` runs it, or nothing. */
async function startSite(): Promise<{ origin: string; stop: () => void } | null> {
  if (!options.site) return null;
  const port = await freePort();
  const child: ChildProcess = spawn(
    "bunx",
    ["vite", "preview", "--host", "127.0.0.1", "--port", `${port}`, "--strictPort"],
    {
      cwd: join(ROOT, "apps/auth-api"),
      detached: true,
      stdio: "ignore",
    },
  );
  const stop = () => {
    if (child.pid !== undefined && child.exitCode === null) process.kill(-child.pid, "SIGTERM");
  };
  const origin = `http://127.0.0.1:${port}`;
  for (let wait = 0; wait < 120; wait += 1) {
    if (child.exitCode !== null) break;
    if (
      await fetch(`${origin}/app`).then(
        (answer) => answer.ok,
        () => false,
      )
    )
      return { origin, stop };
    await new Promise((done) => setTimeout(done, 1000));
  }
  stop();
  throw new Error("The built site does not answer.");
}

async function buildPage(): Promise<string> {
  const outDir = join(OUT, "page");
  await build({
    configFile: false,
    logLevel: "warn",
    root: join(ROOT, "src/renderer/web-rule-page"),
    base: PAGE,
    publicDir: false,
    plugins: [solidPlugin({ performanceTracks: false }), releaseSolidRefs(), tailwindcss({ optimize: false })],
    optimizeDeps: { exclude: ["@norbert_bodziony/bloub", "@norbert_bodziony/bloub/plush"] },
    resolve: { dedupe: ["solid-js", "@solidjs/web"], alias: [{ find: "solid-js/web", replacement: "@solidjs/web" }] },
    build: { outDir, emptyOutDir: true, target: "esnext", chunkSizeWarningLimit: 10_000 },
  });
  return outDir;
}

const site = await startSite();
const pageDir = await buildPage();
const foreign = createServer((request, response) => {
  const name = request.url === "/foreign.js" ? "a script of another origin" : "a module of another origin";
  response.writeHead(200, { "access-control-allow-origin": "*", "content-type": "text/javascript" }).end(MARK(name));
});
const foreignOrigin = await listen(foreign);

/** The test page with the rule and the first script of the web client. The rule comes from the site when it runs. */
async function rulePage(file: string): Promise<{ rule: string; html: string }> {
  const answer = site ? await fetch(`${site.origin}/app`) : null;
  const headers = answer?.headers ?? new Headers(webClientHeaders(crypto.randomUUID(), [SIGNAL]));
  const rule = headers.get("content-security-policy") ?? "";
  const nonce = /'nonce-([^']+)'/u.exec(rule)?.[1] ?? "";
  const start = `<head><script nonce="${nonce}">${WEB_CLIENT_START_SCRIPT}</script>`;
  return { rule, html: readFileSync(file, "utf8").replace("<head>", start) };
}

async function pass(request: IncomingMessage, response: ServerResponse, address: string): Promise<void> {
  const answer = await fetch(address, {
    redirect: "manual",
    headers: { accept: request.headers.accept ?? "*/*", cookie: request.headers.cookie ?? "" },
  });
  const headers = Object.fromEntries(answer.headers);
  for (const name of ["content-length", "content-encoding", "transfer-encoding", "connection"]) delete headers[name];
  response.writeHead(answer.status, headers).end(Buffer.from(await answer.arrayBuffer()));
}

const front = createServer((request, response) => {
  void (async () => {
    const path = new URL(request.url ?? "/", "http://localhost").pathname;
    if (path === `${PAGE}files.json`) {
      response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(FILES));
    } else if (path.startsWith(PAGE)) {
      const file = join(pageDir, path.slice(PAGE.length) || "index.html");
      if (!file.startsWith(pageDir) || !existsSync(file)) return void response.writeHead(404).end();
      const type = { "content-type": TYPES[extname(file)] ?? "application/octet-stream" };
      if (!file.endsWith(".html")) return void response.writeHead(200, type).end(readFileSync(file));
      const { rule, html } = await rulePage(file);
      response.writeHead(200, { ...type, "content-security-policy": rule }).end(html);
    } else if (path === "/api/browser/session") {
      response.writeHead(401, { "content-type": "application/json" }).end(SIGNED_OUT);
    } else if (site) {
      await pass(request, response, `${site.origin}${request.url ?? "/"}`);
    } else if (path === WEB_CLIENT_FRAME_PATH) {
      const answer = webClientFrameResponse();
      response.writeHead(answer.status, Object.fromEntries(answer.headers)).end(await answer.text());
    } else response.writeHead(404).end();
  })().catch((error: unknown) => response.writeHead(502).end(String(error)));
});
const origin = await listen(front);

const WATCH = `
  window.__ran = [];
  window.__stopped = [];
  addEventListener("message", (event) => event.data?.ran && window.__ran.push(event.data.ran));
  document.addEventListener("securitypolicyviolation", (event) => window.__stopped.push(event.effectiveDirective + " " + event.blockedURI.slice(0, 80) + " " + event.sourceFile + ":" + event.lineNumber));
`;

const browser = await engine.launch({
  headless: true,
  ...(options.browser === "chromium" ? { args: ["--use-mock-keychain", "--mute-audio"] } : {}),
  ...(options["browser-executable"]
    ? { executablePath: options["browser-executable"] }
    : options.browser === "chromium"
      ? { channel: "chrome" }
      : {}),
});

async function openPage(address: string): Promise<Page> {
  const look = { viewport: { width: 1280, height: 860 }, locale: "en-US" };
  const context =
    options.browser === "webkit"
      ? await engine.launchPersistentContext(mkdtempSync(join(tmpdir(), `${NAME}-`)), { headless: true, ...look })
      : await browser.newContext(look);
  const page = await context.newPage();
  await page.addInitScript(WATCH);
  await page.goto(`${origin}${address}`);
  return page;
}

const stopped = (page: Page) => page.evaluate<string[]>("window.__stopped.splice(0)");
const picture = (page: Page, name: string) => page.screenshot({ path: join(OUT, `${name}.png`) });

async function attempts(page: Page, place: string): Promise<void> {
  await stopped(page);
  let told = 0;
  for (const [name, source] of Object.entries(ATTEMPTS)) {
    const input = JSON.stringify({ origin: foreignOrigin, name, code: MARK(name) });
    const result = await page.evaluate<{ ran: string[]; stopped: string[] }>(`(${attemptSource(source)})(${input})`);
    told += result.stopped.length;
    checks.add(`${place}: no code runs from ${name}`, result.ran.length === 0, result);
  }
  checks.add(`${place}: the browser tells what the rule stopped`, told > 0, told);
}

async function frameOf(page: Page, selector: string): Promise<Frame> {
  const frame = await (await page.waitForSelector(selector, { timeout: 20_000 })).contentFrame();
  if (!frame) throw new Error(`${selector} shows no page.`);
  return frame;
}

const runsIn = (frame: Frame) =>
  frame
    .getByText("the script of the page runs")
    .waitFor({ timeout: 10_000 })
    .then(
      () => true,
      () => false,
    );

async function agentPage(page: Page, place: string, selector: string): Promise<void> {
  const frame = await frameOf(page, selector);
  checks.add(`${place}: the page of an agent runs its script`, await runsIn(frame));
  const own = await frame.evaluate<{ origin: string; color: string; saved: string }>(`(() => {
    let saved = "open";
    try { localStorage.length; } catch { saved = "closed"; }
    return { origin: self.origin, color: getComputedStyle(document.body).color, saved };
  })()`);
  checks.add(`${place}: it has no part in the site`, own.origin === "null" && own.saved === "closed", own);
  checks.add(`${place}: it has the colors of the app`, own.color !== "rgb(0, 0, 0)", own.color);
}

async function workspace(): Promise<void> {
  const page = await openPage(PAGE);
  await page.getByText("Look at these files").first().waitFor({ timeout: 60_000 });
  await page.waitForTimeout(2_000);
  await picture(page, "chat");
  const shown = await page.evaluate<number>(
    `[...document.querySelectorAll(".message-attachments-group img, .message-image-attachments img")].filter((image) => image.complete && image.naturalWidth > 0).length`,
  );
  checks.add("the chat shows the picture", shown > 0, shown);
  await page.locator("iframe.chat-visual-frame").first().scrollIntoViewIfNeeded();
  await agentPage(page, "in the chat", "iframe.chat-visual-frame");
  const height = await page.evaluate<number>(
    `document.querySelector("iframe.chat-visual-frame").getBoundingClientRect().height`,
  );
  checks.add("in the chat: the frame has the height of its page", height > 80 && height !== 200, height);
  const early = await stopped(page);
  checks.add("the rule stops nothing in the chat", early.length === 0, early);
  for (const [name, selector] of [
    ["paper.pdf", "iframe.file-preview-pdf"],
    ["page.html", ".file-preview-panel iframe.chat-visual-frame, iframe.chat-visual-frame-fill"],
    ["code.ts", ".file-preview-panel pre, .file-preview-panel code"],
  ] as const) {
    await page.locator(`.attachment-preview-button[aria-label*="${name}"]`).first().click();
    const opened = await page.waitForSelector(selector, { timeout: 10_000 }).then(
      () => true,
      () => false,
    );
    await page.waitForTimeout(1_500);
    await picture(page, `preview-${name.replace(".", "-")}`);
    checks.add(`the preview of ${name} opens`, opened);
    if (opened && name === "page.html") await agentPage(page, "in the side panel", "iframe.chat-visual-frame-fill");
    const told = await stopped(page);
    checks.add(`the rule stops nothing in the preview of ${name}`, told.length === 0, told);
  }
  await page.locator('.chat-visual-actions button[aria-label="Use as backdrop"]').first().click({ force: true });
  await agentPage(page, "behind the chat", "iframe.chat-backdrop-media");
  await page.evaluate(
    `localStorage.setItem("codebot.web.appearance", "light"); dispatchEvent(new StorageEvent("storage", { key: "codebot.web.appearance" }))`,
  );
  await page.waitForTimeout(2_000);
  const backdrop = await frameOf(page, "iframe.chat-backdrop-media");
  const scheme = await backdrop.evaluate<string>("getComputedStyle(document.documentElement).colorScheme");
  checks.add(
    "behind the chat: the page follows the light colors",
    scheme === "light" && (await runsIn(backdrop)),
    scheme,
  );
  await picture(page, "backdrop-light");
  const told = await stopped(page);
  checks.add("the rule stops nothing with a backdrop", told.length === 0, told);
  await attempts(page, "in the workspace");
  await page.context().close();
}

/** The same page, but the text of an agent page goes straight into the frame: shows that the test sees a stopped script. */
async function withoutFramePage(): Promise<void> {
  const page = await openPage(`${PAGE}?without-frame-page`);
  const frame = await frameOf(page, "iframe.chat-visual-frame");
  await page.waitForTimeout(3_000);
  checks.add("without the frame page the script of an agent page is stopped", !(await runsIn(frame)));
  await page.context().close();
}

async function framePage(): Promise<void> {
  const page = await openPage(WEB_CLIENT_FRAME_PATH);
  checks.add("the frame page alone has no part in the site", (await page.evaluate("self.origin")) === "null");
  await page.evaluate(
    `dispatchEvent(new MessageEvent("message", { data: { type: "codebot/frame-page/document", html: "<p>written</p>" }, source: window }))`,
  );
  checks.add("the frame page alone takes no document", !(await page.content()).includes("written"));
  await page.context().close();
}

async function signIn(): Promise<void> {
  if (!site) return;
  const answers = await Promise.all([fetch(`${site.origin}/app`), fetch(`${site.origin}/app`)]);
  const rules = answers.map((answer) => answer.headers.get("content-security-policy") ?? "");
  const nonces = rules.map((rule) => /'nonce-([^']+)'/u.exec(rule)?.[1]);
  checks.add(
    "each answer of the site has its own number for its scripts",
    !!nonces[0] && nonces[0] !== nonces[1],
    rules[0],
  );
  const page = await openPage("/app");
  await page.locator('input[type="email"]').first().waitFor({ timeout: 60_000 });
  await picture(page, "sign-in");
  const told = await stopped(page);
  checks.add("the rule stops nothing in the sign-in page", told.length === 0, told);
  await page.evaluate(`localStorage.setItem("codebot.web.appearance", "light")`);
  await page.reload({ waitUntil: "commit" });
  const early = await page
    .waitForFunction(`document.documentElement.dataset.codebotColorScheme === "light"`, undefined, { timeout: 10_000 })
    .then(
      () => true,
      () => false,
    );
  checks.add("the first script of the page sets the colors", early);
  await page.locator('input[type="email"]').first().waitFor({ timeout: 60_000 });
  await attempts(page, "in the sign-in page");
  await page.goto(`${origin}/`);
  await page.locator('a[href="/app"]').first().click({ force: true });
  await page.locator('input[type="email"]').first().waitFor({ timeout: 60_000 });
  const start = await page.evaluate<string>(`performance.getEntriesByType("navigation")[0].name`);
  checks.add(
    "the first page of the site opens the web client as a new page",
    new URL(start).pathname === "/app",
    start,
  );
  await page.context().close();
}

try {
  await checks.scenario("the workspace", workspace);
  await checks.scenario("without the frame page", withoutFramePage);
  await checks.scenario("the frame page", framePage);
  await checks.scenario("the sign-in page", signIn);
} finally {
  await browser.close();
  site?.stop();
  front.close();
  foreign.close();
}
for (const check of checks.list)
  if (!check.passed) process.stdout.write(`FAILED ${check.name}: ${JSON.stringify(check.detail)}\n`);
const passed = await checks.writeReport(NAME);
process.stdout.write(`RESULT: ${passed ? "PASS" : "FAIL"}\n`);
process.exit(passed ? 0 : 1);
