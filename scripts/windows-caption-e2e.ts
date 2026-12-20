import { spawn } from "node:child_process";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import { type Browser, chromium, type Page } from "playwright-core";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/windows-caption");
const SCALES = [1, 1.25, 1.5];
const MIN_DRAG_RUN = 60;

function option(name: string): string | undefined {
  const prefix = `--${name}=`;
  return process.argv.find((argument) => argument.startsWith(prefix))?.slice(prefix.length);
}

interface State {
  name: string;
  query?: string;
  width?: number;
  height?: number;
  scheme?: "dark" | "light";
  setup?: "onboarding";
  steps?: string[];
  prepare?: string;
  fullScreen?: boolean;
  wholeWindowDrag?: boolean;
  escapeCloses?: string;
  skipDrag?: boolean;
}

const rail = (label: string) => `.window-rail [aria-label^="${label}"]`;
const more = (label: string) => [`.window-rail [aria-label="More"]`, `[role="menuitem"]:has-text("${label}")`];
const LONG_MODEL = `(() => {
  const name = document.querySelector(".provider-model-trigger-name span");
  if (name) name.textContent = "A model with a very long name for the widest row that a person can have";
})()`;

const LONG_AGENT = `(() => {
  const title = document.querySelector(".conversation-agent-title");
  if (title) title.textContent = "The head of all the staff with a title that does not end soon";
})()`;
const NEW_BUTTON = ".sidebar [aria-label='New agent'], .sidebar-new-button";

const STATES: State[] = [
  { name: "main" },
  { name: "main-light", scheme: "light" },
  { name: "narrow", width: 960, height: 640 },
  { name: "side-panel", steps: [".side-panel-toggle-slot button"] },
  { name: "side-panel-narrow", width: 960, height: 640, steps: [".side-panel-toggle-slot button"] },
  { name: "settings", steps: [rail("Settings")], escapeCloses: ".settings-page" },
  {
    name: "server-settings",
    steps: ['[aria-label^="Open server menu"]', '[role="menuitem"]:has-text("Server settings")'],
    escapeCloses: ".settings-page",
  },
  { name: "workflows", steps: [rail("Workflows")] },
  { name: "threads", steps: [rail("Threads")] },
  { name: "usage", steps: [rail("Usage")] },
  { name: "library", steps: [rail("Library")] },
  { name: "live-pages", steps: [rail("Live Pages")] },
  { name: "browsers", steps: [rail("Browsers")] },
  { name: "computers", steps: [rail("My computers")] },
  {
    name: "remote-desktop",
    steps: [rail("My computers"), 'button:has-text("Remote desktop"):not([disabled])'],
  },
  {
    name: "remote-desktop-full-screen",
    steps: [rail("My computers"), 'button:has-text("Remote desktop"):not([disabled])'],
    fullScreen: true,
    skipDrag: true,
  },
  { name: "providers", steps: more("Providers") },
  { name: "crm", steps: [rail("CRM")] },
  { name: "menu-open", steps: [NEW_BUTTON], skipDrag: true },
  { name: "dialog-new-agent", steps: [NEW_BUTTON, '[role="menuitem"]:has-text("New agent")'], skipDrag: true },
  { name: "long-model-name", prepare: LONG_MODEL },
  { name: "long-model-name-narrow", width: 960, height: 640, prepare: LONG_MODEL },
  { name: "long-names-narrow", width: 960, height: 640, prepare: `${LONG_MODEL};${LONG_AGENT}` },
  { name: "chat-pop-out", query: "&window=chat&server=local&agent=chief", width: 560, height: 760 },
  { name: "chat-pop-out-narrowest", query: "&window=chat&server=local&agent=chief", width: 500, height: 480 },
  { name: "onboarding", setup: "onboarding", wholeWindowDrag: true },
  {
    name: "add-server",
    steps: ['[aria-label^="Open server menu"]', '[role="menuitem"]:has-text("Add a server")'],
    skipDrag: true,
  },
];

interface Finding {
  state: string;
  scale: number;
  problem: string;
}

function freePort(): Promise<number> {
  return new Promise((done, fail) => {
    const server = createServer();
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      const port = typeof address === "object" && address ? address.port : 0;
      server.close(() => done(port));
    });
  });
}

async function waitForPage(url: string): Promise<void> {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const ready = await fetch(url).then(
      (response) => response.ok,
      () => false,
    );
    if (ready) return;
    await new Promise((next) => setTimeout(next, 250));
  }
  throw new Error(`The page server did not start at ${url}.`);
}

async function open(browser: Browser, base: string, state: State, scale: number): Promise<Page> {
  const context = await browser.newContext({
    viewport: { width: state.width ?? 1200, height: state.height ?? 820 },
    deviceScaleFactor: scale,
    colorScheme: state.scheme ?? "dark",
  });
  const page = await context.newPage();
  await page.addInitScript((setup) => {
    let api: unknown;
    Object.defineProperty(window, "codebot", {
      configurable: true,
      get: () => api,
      set: (value) => {
        if (value && !value.windowCaptionE2e) {
          const info = value.getAppInfo.bind(value);
          value.getAppInfo = async () => ({ ...(await info()), platform: "win32" });
          if (setup === "onboarding") {
            value.getSetupState = async () => ({ completed: false, preferredProvider: null, preferredModel: null });
          }
          value.windowCaptionE2e = true;
        }
        api = value;
      },
    });
  }, state.setup ?? null);
  await page.goto(`${base}/index.html?mode=mock&caption=windows${state.query ?? ""}`);
  await page.waitForSelector(".window-caption");
  await page.waitForFunction(() => document.querySelector("#root")?.childElementCount);
  await page.waitForLoadState("networkidle");
  await page.evaluate(() => document.fonts.ready);
  if (state.scheme) {
    await page.evaluate(
      (scheme) => document.documentElement.setAttribute("data-codebot-color-scheme", scheme),
      state.scheme,
    );
  }
  return page;
}

async function settle(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((done) => {
        let last = performance.now();
        const observer = new MutationObserver(() => {
          last = performance.now();
        });
        observer.observe(document.body, { childList: true, subtree: true });
        const check = () => {
          if (performance.now() - last > 400) {
            observer.disconnect();
            done();
          } else requestAnimationFrame(check);
        };
        requestAnimationFrame(check);
      }),
  );
}

async function inspect(page: Page, state: State) {
  return page.evaluate(
    async ({ minRun, wholeWindowDrag, dragModule }) => {
      const drag: { isDragTarget: (target: Element) => boolean } = await import(dragModule);
      const isDragTarget = drag.isDragTarget;
      const caption = document.querySelector(".window-caption");
      if (!(caption instanceof HTMLElement)) return { problems: ["The window buttons are not in the page."], run: 0 };
      const problems: string[] = [];
      const shown = getComputedStyle(caption).display !== "none";
      const safe = caption.getBoundingClientRect();
      const describe = (element: Element) =>
        `${element.tagName.toLowerCase()}.${[...element.classList].slice(0, 2).join(".")}`;
      if (shown) {
        const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
        for (let node = walker.nextNode(); node; node = walker.nextNode()) {
          if (!(node instanceof Element) || caption.contains(node)) continue;
          const leaf =
            node.matches("button, a, input, select, textarea, svg, img, [role=button], [role=tab]") ||
            [...node.childNodes].some((child) => child.nodeType === Node.TEXT_NODE && child.textContent?.trim());
          if (!leaf) continue;
          const style = getComputedStyle(node);
          if (style.visibility === "hidden" || style.display === "none" || Number(style.opacity) === 0) continue;
          if (node.closest("[inert], [aria-hidden='true'], [hidden]")) continue;
          const box = node.getBoundingClientRect();
          if (box.width === 0 || box.height === 0) continue;
          const left = Math.max(box.left, safe.left);
          const right = Math.min(box.right, safe.right);
          const top = Math.max(box.top, safe.top);
          const bottom = Math.min(box.bottom, safe.bottom);
          if (right - left <= 0.5 || bottom - top <= 0.5) continue;
          caption.style.pointerEvents = "none";
          const front = document.elementFromPoint((left + right) / 2, (top + bottom) / 2);
          caption.style.pointerEvents = "";
          if (front && (node.contains(front) || front.contains(node))) {
            const path = [];
            for (let at: Element | null = node; at && at !== document.body && path.length < 4; at = at.parentElement) {
              path.push(describe(at));
            }
            problems.push(`Under the window buttons: ${path.join(" < ")}`);
          }
        }
        for (const button of caption.querySelectorAll("button")) {
          const box = button.getBoundingClientRect();
          const top = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
          if (!top || !button.contains(top)) problems.push(`${button.getAttribute("aria-label")} is covered.`);
          if (!button.getAttribute("aria-label")) problems.push("A window button has no name.");
        }
        if (Math.round(innerWidth - safe.right) !== 0 || Math.round(safe.top) !== 0) {
          problems.push("The window buttons are not in the top right corner.");
        }
      }
      let run = 0;
      let longest = 0;
      const limit = shown ? safe.left : innerWidth;
      for (let x = 2; x < limit; x += 2) {
        const at = document.elementFromPoint(x, 18);
        if (at && isDragTarget(at)) {
          run += 2;
          longest = Math.max(longest, run);
        } else run = 0;
      }
      if (!wholeWindowDrag && longest < minRun)
        problems.push(`The longest empty drag area in the top row is ${longest} px.`);
      if (wholeWindowDrag && longest < minRun) problems.push(`The screen has no drag area at the top (${longest} px).`);
      return { problems, run: longest };
    },
    {
      minRun: state.skipDrag ? 0 : MIN_DRAG_RUN,
      wholeWindowDrag: state.wholeWindowDrag === true,
      dragModule: "/src/window-drag.ts",
    },
  );
}

async function inspectIcons(page: Page, state: State, scale: number): Promise<string[]> {
  if (state.fullScreen) return [];
  const problems: string[] = [];
  const root = page.locator(":root");
  const before = await root.evaluate((element) => ({
    font: element.hasAttribute("data-codebot-caption-font"),
    maximized: element.hasAttribute("data-codebot-caption-maximized"),
  }));
  const show = (frame: typeof before) =>
    root.evaluate((element, next) => {
      element.toggleAttribute("data-codebot-caption-font", next.font);
      element.toggleAttribute("data-codebot-caption-maximized", next.maximized);
    }, frame);
  for (const font of [false, true]) {
    for (const maximized of [false, true]) {
      await show({ font, maximized });
      const kind = font ? "font" : "svg";
      const expected = [`minimize:${kind}`, `${maximized ? "restore" : "maximize"}:${kind}`, `close:${kind}`];
      const shown = await page.evaluate(() =>
        [...document.querySelectorAll(".window-caption button")].map((button) =>
          [...button.querySelectorAll("[data-caption-icon]")]
            .filter((icon) => icon.getClientRects().length > 0)
            .map((icon) => `${icon.getAttribute("data-caption-icon")}:${icon.matches("svg") ? "svg" : "font"}`)
            .join(" + "),
        ),
      );
      const frame = maximized ? "maximized" : "normal";
      if (shown.join() !== expected.join()) {
        problems.push(`Icons of the ${frame} window: ${shown.join(", ")}. Expected: ${expected.join(", ")}.`);
      }
      if (state.name === "main" || state.name === "main-light") {
        const width = page.viewportSize()?.width ?? 1200;
        await page.screenshot({
          path: join(OUT, `icons-${state.name}-${kind}-${frame}@${scale}.png`),
          clip: { x: width - 200, y: 0, width: 200, height: 48 },
        });
      }
    }
  }
  await show(before);
  return problems;
}

async function run(): Promise<void> {
  rmSync(OUT, { recursive: true, force: true });
  mkdirSync(OUT, { recursive: true });
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  const server = spawn(
    join(ROOT, "node_modules/.bin/vite"),
    [
      "--config",
      "crates/tauri-shell/web/vite.config.ts",
      "--port",
      String(port),
      "--strictPort",
      "--host",
      "127.0.0.1",
    ],
    { cwd: ROOT, stdio: "ignore" },
  );
  const executable = option("browser-executable");
  const only = option("only")?.split(",");
  const findings: Finding[] = [];
  const results: { state: string; scale: number; dragRun: number; problems: string[] }[] = [];
  let browser: Browser | undefined;
  try {
    await waitForPage(`${base}/index.html`);
    browser = await chromium.launch(executable ? { executablePath: executable } : { channel: "chrome" });
    for (const state of STATES) {
      if (only && !only.includes(state.name)) continue;
      for (const scale of SCALES) {
        const page = await open(browser, base, state, scale);
        const problems: string[] = [];
        await settle(page);
        for (const step of state.steps ?? []) {
          const clicked = await page.click(step, { timeout: 5000 }).then(
            () => true,
            () => false,
          );
          if (!clicked) problems.push(`The step ${step} did not work: the state was not reached.`);
          await settle(page);
        }
        await page.mouse.move(600, 500);
        if (state.prepare) await page.evaluate(state.prepare);
        if (state.fullScreen) {
          await page.evaluate(() => document.documentElement.toggleAttribute("data-codebot-caption-fullscreen", true));
        }
        await settle(page);
        const found = await inspect(page, state);
        problems.push(...found.problems, ...(await inspectIcons(page, state, scale)));
        await page.screenshot({ path: join(OUT, `${state.name}@${scale}.png`) });
        if (state.escapeCloses) {
          await page.keyboard.press("Escape");
          const closed = await page.waitForSelector(state.escapeCloses, { state: "detached", timeout: 3000 }).then(
            () => true,
            () => false,
          );
          if (!closed) problems.push("Escape did not close the page.");
        }
        results.push({ state: state.name, scale, dragRun: found.run, problems });
        for (const problem of problems) findings.push({ state: state.name, scale, problem });
        process.stdout.write(
          `${problems.length === 0 ? "ok  " : "FAIL"} ${state.name} @${scale} drag ${found.run}px\n`,
        );
        for (const problem of problems) process.stdout.write(`     ${problem}\n`);
        await page.context().close();
      }
    }
  } finally {
    await browser?.close();
    server.kill();
  }
  writeFileSync(join(OUT, "summary.json"), `${JSON.stringify({ ok: findings.length === 0, results }, null, 2)}\n`);
  if (findings.length > 0) process.exitCode = 1;
}

await run();
