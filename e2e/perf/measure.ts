// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: recorder script: fixture JSON has no static type; replay compares it against the recording.
// RAM measurement of the Electron app (flags off / Rust parts on) and the Tauri shell. See
// 69bec9a41:docs/rust-migration/status/perf-ram.md. Run through ~/Developer/heavy-lock.sh, after e2e/perf/build.sh:
//   node node_modules/tsx/dist/cli.mjs e2e/perf/measure.ts --plan A,B,C --runs 3 --out .codebot-build/perf/runs/<id>
import { type ChildProcess, spawn } from "node:child_process";
import { copyFileSync, existsSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import type { Page } from "playwright-core";
import { call, sendAndWait, waitForReply } from "../harness/codebot";
import { ensureElectron } from "../harness/electron-dist";
import { appEnvironment, makeFolders, writeChildLauncher, writeCodexLauncher } from "../harness/environment";
import { REPO } from "../harness/paths";
import { freePort } from "../harness/ports";
import { descendants, killTree, processTable } from "../harness/processes";
import { until } from "../harness/scenario";
import { startEgressProxy } from "../mocks/egress-proxy";
import { PAGE_TITLE, startWebMock } from "../mocks/web";
import { PerfElectron, type WindowMode } from "./electron";
import { electronSet, type ProcessSet, type Sample, samplePoint, tauriSet, webkitProcesses } from "./procs";
import { importSmallBoard } from "./velm-board";

const { values } = parseArgs({
  options: {
    plan: { type: "string", default: "A,B,C" },
    runs: { type: "string", default: "3" },
    out: { type: "string" },
    "idle-min": { type: "string", default: "10" },
    "hidden-runs": { type: "string", default: "0" },
    "first-rep": { type: "string", default: "1" },
    sequential: { type: "boolean", default: false },
  },
});
const OUT = resolve(
  values.out ?? join(REPO, ".codebot-build", "perf", "runs", new Date().toISOString().replace(/[:.]/gu, "-")),
);
const RUNS = Number(values.runs);
const IDLE_MS = Number(values["idle-min"]) * 60_000;
const HIDDEN_RUNS = Number(values["hidden-runs"]);
const PLAN = (values.plan ?? "A,B,C").split(",").map((entry) => entry.trim());
const PERF = join(REPO, ".codebot-build", "perf");
const BIN = join(PERF, "bin");
await mkdir(OUT, { recursive: true });

const VELMD_SOURCE = join(homedir(), "Developer", ".cargo-target-velm", "debug", "velmd");
const VELMD = join(OUT, "velmd");
if (existsSync(VELMD_SOURCE) && !existsSync(VELMD)) copyFileSync(VELMD_SOURCE, VELMD);
await chmod(VELMD, 0o755).catch(() => undefined);

const log = (message: string) => process.stdout.write(`${new Date().toISOString().slice(11, 19)} ${message}\n`);
const sleep = (ms: number) => new Promise((done) => setTimeout(done, Math.max(0, ms)));

type Point = "idle60" | "turn" | "browser" | "velm" | "idle10m";

interface PointResult {
  point: Point;
  status: "ok" | "n/a" | "failed";
  note: string | null;
  sample: Sample | null;
  readings: Array<{ footprintBytes: number; rssBytes: number; count: number }>;
  dom: number | null;
  detail: unknown;
}

interface SessionRecord {
  variant: string;
  rep: number;
  flags: Record<string, string>;
  windowMode: string;
  startedAt: string;
  startupMs: number | null;
  startupDetail: unknown;
  points: PointResult[];
  error: string | null;
  quit: unknown;
}

function saveSession(record: SessionRecord): void {
  writeFileSync(join(OUT, `${record.variant}-${record.rep}.json`), `${JSON.stringify(record, null, 2)}\n`);
}

// B: the switches that pass the e2e harness (run full-3, 2026-12-09) plus Velm. Left out: the 14 CODEBOT_RUST_DB_<AREA>
// switches (start blocks about 60 s), RUNTIME turns/channels/data (turn differs), MESSAGING (writes the real keychain on
// connect). The browser switches stay in: the page loads; only its title is not reported (e2e "browser" FAIL).
const B_FLAGS: Record<string, string> = {
  CODEBOT_RUST_CORE: "1",
  CODEBOT_RUST_GROUPS: "explorer,localServers",
  CODEBOT_RUST_WORKSPACE: "1",
  CODEBOT_RUST_WHATSAPP: "1",
  CODEBOT_RUST_DB: "1",
  CODEBOT_RUST_PROVIDERS: "1",
  CODEBOT_RUST_ACP_FACADE: "1",
  CODEBOT_RUST_CLAUDE: "1",
  CODEBOT_RUST_RUNTIME: "1",
  CODEBOT_RUST_WORKFLOWS: "1",
  CODEBOT_RUST_BROWSER: "1",
  CODEBOT_RUST_BROWSER_PAGES: "1",
  CODEBOT_RUST_TEAM: "1",
  CODEBOT_RUST_SERVICES: "1",
  CODEBOT_RUST_CATALOG: "1",
  CODEBOT_VELM: "1",
};
const B_BINS: Record<string, string> = {
  CODEBOT_RUST_CORE_BIN: join(BIN, "codebot-core"),
  CODEBOT_DB_HOST_BIN: join(BIN, "codebot-db-host"),
  CODEBOT_MAIN_DB_BIN: join(BIN, "codebot-main-db"),
  CODEBOT_PROVIDER_HOST_BIN: join(BIN, "provider-host"),
  CODEBOT_BROWSER_HOST_BIN: join(BIN, "codebot-browser-host"),
  CODEBOT_VELMD_PATH: VELMD,
};

const electronPath = PLAN.some((entry) => entry !== "C") || HIDDEN_RUNS > 0 ? await ensureElectron() : "";

async function domCount(page: Page): Promise<number> {
  return page.evaluate(() => document.getElementsByTagName("*").length).catch(() => -1);
}

// A string, not a function: tsx adds `__name` helpers to named inner functions, which the page does not have.
const AGENT_SHOWN = `(async () => {
  const agents = await window.codebot.agent.listAgents();
  const name = (agents[0] && agents[0].name) || "";
  const isShown = () => name !== "" && ((document.body && document.body.textContent) || "").includes(name);
  if (!isShown()) {
    await new Promise((resolve) => {
      const observer = new MutationObserver(() => {
        if (!isShown()) return;
        observer.disconnect();
        resolve();
      });
      observer.observe(document.documentElement, { childList: true, subtree: true, characterData: true });
    });
  }
  return { at: performance.timeOrigin + performance.now(), name, dom: document.getElementsByTagName("*").length };
})()`;

// Opens the side panel (toggle button) and picks the local page's tab in its header.
const SHOW_BROWSER_PANEL = `(async () => {
  const steps = [];
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const toggle = document.querySelector('button[aria-label="Open side panel"]');
  if (toggle) { toggle.click(); steps.push("toggle"); }
  await wait(1500);
  const launch = [...document.querySelectorAll(".side-panel-launch")].find((el) => (el.textContent || "").trim() === "Open Browser");
  if (launch) { launch.click(); steps.push("launcher"); }
  await wait(1500);
  const tab = [...document.querySelectorAll(".side-panel-page-tab .side-panel-tab-select")].find((el) => { const text = el.textContent || ""; return text.includes(${JSON.stringify(PAGE_TITLE)}) || text.includes("page.html"); });
  if (tab) { tab.click(); steps.push("tab"); }
  return { steps, tabs: document.querySelectorAll(".side-panel-page-tab").length };
})()`;

// Opens the first agent's chat the way a user does: a click on its entry in the side bar.
const OPEN_AGENT_CHAT = `(async () => {
  const agents = await window.codebot.agent.listAgents();
  const name = (agents[0] && agents[0].name) || "";
  const hits = [...document.querySelectorAll("body *")].filter((element) => element.children.length === 0 && (element.textContent || "").trim() === name);
  const target = hits.map((element) => element.closest("button, a, [role=button], [role=link], [role=option], [role=treeitem], li")).find(Boolean);
  if (!target) return { clicked: false, hits: hits.length };
  target.click();
  return { clicked: true, hits: hits.length, tag: target.tagName, role: target.getAttribute("role") };
})()`;

/** Wall-clock time when the first agent's name is in the page (MutationObserver, no polling gap). */
async function whenAgentShown(page: Page): Promise<{ at: number; name: string; dom: number }> {
  return page.evaluate(AGENT_SHOWN);
}

function pointOk(point: Point, measured: { median: Sample; readings: PointResult["readings"] }): PointResult {
  return {
    point,
    status: "ok",
    note: null,
    sample: measured.median,
    readings: measured.readings,
    dom: null,
    detail: null,
  };
}

function pointNa(point: Point, note: string, status: "n/a" | "failed" = "n/a", detail: unknown = null): PointResult {
  return { point, status, note, sample: null, readings: [], dom: null, detail };
}

function withLimit<T>(promise: Promise<T>, ms: number, label: string): Promise<T> {
  return Promise.race([
    promise,
    sleep(ms).then(() => {
      throw new Error(`${label}: no answer in ${ms} ms (the hidden page may be suspended)`);
    }),
  ]);
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// ---------------------------------------------------------------- Electron (A, B, H)

async function electronSession(variant: string, rep: number, windowMode: WindowMode): Promise<{ tail: Promise<void> }> {
  const flags = variant === "B" ? B_FLAGS : {};
  const record: SessionRecord = {
    variant,
    rep,
    flags,
    windowMode,
    startedAt: new Date().toISOString(),
    startupMs: null,
    startupDetail: null,
    points: [],
    error: null,
    quit: null,
  };
  const root = await mkdtemp(join(tmpdir(), `codebot-perf-${variant}${rep}-`));
  const folders = await makeFolders(root);
  const web = await startWebMock();
  const egress = await startEgressProxy();
  const codexLog = join(root, "codex.jsonl");
  writeFileSync(codexLog, "");
  const env = appEnvironment({
    folders,
    profile: { name: variant, owner: "perf", flags, sidecars: [], note: "" },
    binaryOverrides: variant === "B" ? B_BINS : {},
    rendererUrl: "",
    codexLauncher: await writeCodexLauncher(folders),
    codexLog,
    proxyUrl: egress.origin,
  });
  delete env.ELECTRON_RENDERER_URL;
  const childLauncher = await writeChildLauncher(folders, electronPath, egress.origin);
  const launch = async (label: string) =>
    PerfElectron.launch({
      electron: electronPath,
      profileDir: folders.profile,
      env,
      cdpPort: await freePort(),
      inspectorPort: await freePort(),
      logPath: join(OUT, `${variant}-${rep}-${label}.log`),
      childLauncher,
      extraArgs: [`--proxy-server=${egress.origin}`],
      windowMode,
    });
  const cleanup = async () => {
    await Promise.allSettled([web.close(), egress.close()]);
    await rm(root, { recursive: true, force: true, maxRetries: 3 }).catch(() => undefined);
  };
  let app: PerfElectron | null = null;
  try {
    // Prep launch (not measured): finish setup and make one agent, as a returning user has.
    log(`${variant}${rep}: prep launch`);
    const prep = await launch("prep");
    app = prep;
    const prepPage = await prep.page();
    await call(prepPage, "saveSetup", { preferredProvider: "codex", preferredModel: "gpt-5.5" });
    await until(
      "local server online",
      () => call<Array<{ kind: string; state: string }>>(prepPage, "servers.list"),
      (list) => list.some((server) => server.kind === "local" && server.state === "online"),
      90_000,
    );
    const created = await call<{ id: string }>(prepPage, "agent.createAgent", {
      name: "Perf Agent",
      description: "RAM measurement.",
      avatarSeed: "perf-agent",
      avatarHue: null,
      initialMessage: "Hello from the RAM measurement (prep).",
      provider: "codex",
      model: "gpt-5.5",
    });
    await waitForReply(prepPage, created.id, new Set(), "E2E reply:", Date.now(), 120_000);
    const prepQuit = await prep.quit(20_000);
    log(`${variant}${rep}: prep done (quit ${prepQuit.ms} ms, exited ${prepQuit.exited})`);
    app = null;
    await sleep(3_000);

    // Measured launch.
    log(`${variant}${rep}: measured launch`);
    const measured = await launch("run");
    app = measured;
    const set: ProcessSet = electronSet(measured.pid, root);
    const page = await measured.page();
    const codebotReadyMs = Date.now() - measured.spawnedAt;
    const shown = await Promise.race([
      whenAgentShown(page),
      sleep(120_000).then(() => {
        throw new Error("The agent did not show in 120 s.");
      }),
    ]);
    record.startupMs = Math.round(shown.at - measured.spawnedAt);
    record.startupDetail = {
      codebotReadyMs,
      hookResumedMs: measured.resumedAt - measured.spawnedAt,
      agentShownDom: shown.dom,
    };
    log(`${variant}${rep}: agent shown after ${record.startupMs} ms`);
    await measured.detach();

    // 1. idle 60 s after start.
    await sleep(measured.spawnedAt + 60_000 - Date.now());
    const idle = pointOk("idle60", await samplePoint(set, measured.spawnedAt));
    idle.dom = await domCount(await measured.page());
    await measured.detach();
    record.points.push(idle);
    saveSession(record);
    log(`${variant}${rep}: idle60 ${(idle.sample?.totals.footprintBytes ?? 0) / 2 ** 20} MiB`);

    if (windowMode === "hidden") {
      record.quit = await measured.quit(60_000);
      app = null;
      saveSession(record);
      await cleanup();
      return { tail: Promise.resolve() };
    }

    // 2. one chat turn through the fake provider (the message holds the local page link for step 3).
    try {
      const turnPage = await measured.page();
      const opened = await turnPage.evaluate(OPEN_AGENT_CHAT);
      await sleep(2_000);
      const turn = await sendAndWait(
        turnPage,
        created.id,
        `Hello from the RAM measurement. Local page: ${web.pageUrl}`,
        "E2E reply:",
        120_000,
      );
      await measured.detach();
      await sleep(15_000);
      const point = pointOk("turn", await samplePoint(set, measured.spawnedAt));
      point.detail = { turnMs: turn.ms, opened };
      point.dom = await domCount(await measured.page());
      await measured.detach();
      record.points.push(point);
    } catch (error) {
      record.points.push(pointNa("turn", errorText(error), "failed"));
      await measured.detach();
    }
    saveSession(record);

    // 3. browser panel on the local page: browser.open (as the panel's address bar does), then the side panel is opened
    // and the tab is picked with clicks, as a user does. No link click: a link can go to the system browser.
    try {
      const browserPage = await measured.page();
      const thread = await call<{ threadId: string | null }>(browserPage, "agent.readConversation", created.id);
      await call(browserPage, "browser.open", {
        url: web.pageUrl,
        ownerAgentId: created.id,
        ...(thread.threadId ? { ownerThreadId: thread.threadId } : {}),
        focus: false,
      });
      let tabs = await until(
        "the tab shows the local page",
        () =>
          call<Array<{ id: string; title: string; loading: boolean; url: string }>>(browserPage, "browser.listTabs"),
        (list) => list.some((tab) => tab.url === web.pageUrl && !tab.loading),
        60_000,
        500,
      );
      const opened = await browserPage.evaluate(SHOW_BROWSER_PANEL);
      await sleep(3_000);
      const route = { opened };
      const panel = await browserPage.evaluate(
        `({ browserPanelNodes: document.querySelectorAll('[class*="browser"]').length, selectedTab: document.querySelector(".side-panel-page-tab [aria-selected=true], .side-panel-page-tab[aria-selected=true]") !== null })`,
      );
      tabs = await call(browserPage, "browser.listTabs");
      await measured.detach();
      await sleep(15_000);
      const point = pointOk("browser", await samplePoint(set, measured.spawnedAt));
      point.detail = { route, tabs: tabs.map((tab) => ({ title: tab.title, url: tab.url })), ...panel };
      point.dom = await domCount(await measured.page());
      await measured.detach();
      record.points.push(point);
    } catch (error) {
      record.points.push(pointNa("browser", errorText(error), "failed"));
      await measured.detach();
    }
    saveSession(record);

    // 4. Velm tab on a small board (needs CODEBOT_VELM, which needs the Rust core).
    if (flags.CODEBOT_VELM === "1") {
      try {
        const velmPage = await measured.page();
        const info = await call<{ url: string; token: string }>(velmPage, "velm.connectInfo");
        const board = await importSmallBoard(new URL(info.url).origin, info.token);
        await call(velmPage, "velm.openBoard", { id: board.id });
        const state = await until(
          "the Velm page has a canvas",
          () =>
            velmPage.evaluate(() => {
              const frame = [...document.querySelectorAll("iframe")].find((element) =>
                element.src.includes("/velm/boards.html"),
              );
              const doc = frame?.contentDocument;
              const inner = doc
                ? [...doc.querySelectorAll("iframe")].map((f) => f.contentDocument).filter(Boolean)
                : [];
              return {
                frame: Boolean(frame),
                boardFrames: inner.length,
                canvas: inner.reduce((n, d) => n + (d ? d.querySelectorAll("canvas").length : 0), 0),
                gpu: typeof (navigator as { gpu?: unknown }).gpu,
                text: (doc?.body?.textContent ?? "").slice(0, 200),
              };
            }),
          (value) => value.frame && value.canvas > 0,
          60_000,
          500,
        ).catch((error: unknown) => ({ error: errorText(error) }));
        await measured.detach();
        await sleep(20_000);
        const point = pointOk("velm", await samplePoint(set, measured.spawnedAt));
        point.detail = { board, state };
        point.dom = await domCount(await measured.page());
        await measured.detach();
        record.points.push(point);
      } catch (error) {
        record.points.push(pointNa("velm", errorText(error), "failed"));
        await measured.detach();
      }
    } else {
      record.points.push(pointNa("velm", "Velm needs CODEBOT_VELM and CODEBOT_RUST_CORE; flags are off in A."));
    }
    saveSession(record);
    log(`${variant}${rep}: active phase done, idle tail ${IDLE_MS / 60_000} min`);
  } catch (error) {
    record.error = errorText(error);
    log(`${variant}${rep}: FAILED ${record.error}`);
    if (app) record.quit = await app.quit(30_000).catch((e: unknown) => errorText(e));
    saveSession(record);
    await cleanup();
    return { tail: Promise.resolve() };
  }

  // 5. the idle tail runs while the next session starts.
  const running = app;
  const tail = (async () => {
    try {
      await sleep(IDLE_MS);
      if (!running) return;
      const point = pointOk("idle10m", await samplePoint(set0(running, root), running.spawnedAt));
      point.dom = await domCount(await running.page());
      await running.detach();
      record.points.push(point);
      record.quit = await running.quit(60_000);
    } catch (error) {
      record.points.push(pointNa("idle10m", errorText(error), "failed"));
      if (running) record.quit = await running.quit(30_000).catch((e: unknown) => errorText(e));
    }
    saveSession(record);
    await cleanup();
    log(`${variant}${rep}: done`);
  })();
  return { tail };
}

function set0(app: PerfElectron, root: string): ProcessSet {
  return electronSet(app.pid, root);
}

// ---------------------------------------------------------------- Tauri (C)

interface Control {
  origin: string;
  send(cmd: string, args?: unknown): Promise<{ ok: boolean; data?: unknown; error?: string; dom?: number }>;
  ready: Promise<{ at: number; name: string; dom: number }>;
  hello: Promise<{ at: number; href: string }>;
  close(): Promise<void>;
}

async function controlServer(): Promise<Control> {
  const queue: Array<{ cmd: string; args?: unknown }> = [];
  const waiting: ServerResponse[] = [];
  const results: Array<(value: { ok: boolean; data?: unknown; error?: string; dom?: number }) => void> = [];
  let resolveReady: (value: { at: number; name: string; dom: number }) => void = () => {};
  let resolveHello: (value: { at: number; href: string }) => void = () => {};
  const ready = new Promise<{ at: number; name: string; dom: number }>((done) => {
    resolveReady = done;
  });
  const hello = new Promise<{ at: number; href: string }>((done) => {
    resolveHello = done;
  });
  const flush = () => {
    while (queue.length > 0 && waiting.length > 0) {
      const response = waiting.shift();
      const command = queue.shift();
      response?.end(JSON.stringify(command));
    }
  };
  const body = (request: IncomingMessage) =>
    new Promise<string>((done) => {
      let text = "";
      request.on("data", (chunk) => {
        text += chunk;
      });
      request.on("end", () => done(text));
    });
  const server = createServer(async (request, response) => {
    response.setHeader("access-control-allow-origin", "*");
    response.setHeader("content-type", "application/json");
    const path = request.url ?? "/";
    if (request.method === "OPTIONS") {
      response.setHeader("access-control-allow-methods", "GET, POST");
      response.setHeader("access-control-allow-headers", "content-type");
      response.end();
      return;
    }
    if (path === "/next") {
      waiting.push(response);
      const timer = setTimeout(() => {
        const index = waiting.indexOf(response);
        if (index >= 0) {
          waiting.splice(index, 1);
          response.end(JSON.stringify({ cmd: "idle" }));
        }
      }, 20_000);
      response.on("close", () => clearTimeout(timer));
      flush();
      return;
    }
    const text = await body(request);
    if (path === "/ready") resolveReady(JSON.parse(text));
    if (path === "/hello") resolveHello(JSON.parse(text));
    if (path === "/result") results.shift()?.(JSON.parse(text));
    response.end("{}");
  });
  const port = await freePort();
  await new Promise<void>((done) => server.listen(port, "127.0.0.1", () => done()));
  return {
    origin: `http://127.0.0.1:${port}`,
    ready,
    hello,
    send(cmd, args) {
      return new Promise((done) => {
        results.push(done);
        queue.push({ cmd, args });
        flush();
      });
    },
    close: () =>
      new Promise((done) => {
        for (const response of waiting.splice(0)) response.end(JSON.stringify({ cmd: "stop" }));
        server.close(() => done());
        server.closeAllConnections();
      }),
  };
}

/** WebKit XPC services that a Tauri session owns (assigned while that session's active phase runs). */
const webkitOwner = new Map<number, string>();
let activeTauri: string | null = null;
function watchWebkit(): void {
  const owner = activeTauri;
  for (const row of webkitProcesses()) {
    if (webkitOwner.has(row.pid)) continue;
    webkitOwner.set(row.pid, owner ?? "unassigned");
    if (!owner) log(`WARNING: WebKit process ${row.pid} appeared while no Tauri session was starting`);
  }
}

async function tauriSession(rep: number, mode: "base" | "velm"): Promise<{ tail: Promise<void> }> {
  const variant = mode === "velm" ? "V" : "C";
  const key = `${variant}${rep}`;
  const record: SessionRecord = {
    variant,
    rep,
    flags: { CODEBOT_VELM: "1", SPIKE_MODE: "explorer", CODEBOT_SHELL_TEST: "1" },
    windowMode: "hidden (CODEBOT_SHELL_TEST)",
    startedAt: new Date().toISOString(),
    startupMs: null,
    startupDetail: null,
    points: [],
    error: null,
    quit: null,
  };
  const root = await mkdtemp(join(tmpdir(), `codebot-perf-${key}-`));
  const home = join(root, "home");
  const userData = join(root, "user-data");
  const workspace = join(root, "workspace");
  for (const folder of [home, userData, workspace]) await mkdir(folder, { recursive: true });
  await writeFile(join(workspace, "README.md"), "# RAM measurement workspace\n");
  const control = await controlServer();
  const script = join(root, "page.js");
  const source = await readFile(join(REPO, "e2e", "perf", "tauri-page.js"), "utf8");
  await writeFile(script, source.replaceAll("__PERF_CONTROL__", control.origin));
  const egress = await startEgressProxy();
  const env: NodeJS.ProcessEnv = {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    HOME: home,
    TMPDIR: process.env.TMPDIR,
    USER: process.env.USER,
    LANG: "en_US.UTF-8",
    CODEBOT_SHELL_TEST: "1",
    SPIKE_MODE: "explorer",
    CODEBOT_TAURI_FOLDERS: workspace,
    CODEBOT_USER_DATA: userData,
    CODEBOT_VELM: "1",
    CODEBOT_VELMD_PATH: VELMD,
    SPIKE_EVAL_FILE: script,
    SPIKE_REPORT_DIR: root,
    HTTP_PROXY: egress.origin,
    HTTPS_PROXY: egress.origin,
    ALL_PROXY: egress.origin,
    NO_PROXY: "127.0.0.1,localhost,::1",
  };
  const logFd = openSync(join(OUT, `${key}-run.log`), "a");
  watchWebkit();
  activeTauri = key;
  const spawnedAt = Date.now();
  const child: ChildProcess = spawn(join(BIN, "codebot-tauri-shell"), [], {
    env,
    stdio: ["ignore", logFd, logFd],
    detached: true,
  });
  const pid = child.pid ?? -1;
  const watcher = setInterval(watchWebkit, 250);
  const owned = () => [...webkitOwner.entries()].filter(([, owner]) => owner === key).map(([pidValue]) => pidValue);
  const set = tauriSet(pid, owned);
  let exited = false;
  child.on("exit", () => {
    exited = true;
  });
  const stop = async () => {
    const tree = [pid, ...descendants(pid, processTable()).map((row) => row.pid)];
    try {
      process.kill(pid, "SIGTERM");
    } catch {}
    for (let index = 0; index < 40 && !exited; index += 1) await sleep(250);
    try {
      process.kill(-pid, "SIGKILL");
    } catch {}
    killTree(processTable().filter((row) => tree.includes(row.pid)));
    await sleep(3_000);
    const left = processTable().filter((row) => owned().includes(row.pid) || tree.includes(row.pid));
    await control.close().catch(() => undefined);
    await egress.close().catch(() => undefined);
    await rm(root, { recursive: true, force: true, maxRetries: 3 }).catch(() => undefined);
    return { exitedOnTerm: exited, leftovers: left.map((row) => row.command.slice(0, 120)) };
  };
  try {
    const hello = await Promise.race([control.hello, sleep(120_000).then(() => null)]);
    if (!hello) throw new Error("The Tauri page script did not start in 120 s.");
    const ready = await Promise.race([control.ready, sleep(120_000).then(() => null)]);
    if (!ready) throw new Error("The Tauri app did not show an agent in 120 s.");
    record.startupMs = ready.at - spawnedAt;
    record.startupDetail = { pageScriptMs: hello.at - spawnedAt, agentShownDom: ready.dom, agent: ready.name };
    log(`${key}: agent shown after ${record.startupMs} ms`);

    // The test-mode window is hidden, and WebKit stops the hidden page's JavaScript about 8 s after the load
    // (measured: timers and fetch stop). So every action runs at once after the first agent shows, and the later
    // points are only read from outside. Mode "base": no action. Mode "velm": Velm board right away.
    const suspendedNote =
      "Not measured: the shell has no agent runtime, provider or browser channel yet, and its hidden test-mode page is suspended by WebKit about 8 s after load, so no later action can be driven.";
    if (mode === "velm") {
      try {
        const started = await withLimit(control.send("velm", {}), 30_000, "velm:connect-info");
        if (!started.ok) throw new Error(started.error ?? "velm:connect-info failed");
        const runtime: { url: string; token: string } = JSON.parse(
          await readFile(join(userData, "velm", "runtime.json"), "utf8"),
        );
        const board = await importSmallBoard(new URL(runtime.url).origin, runtime.token);
        const opened = await withLimit(control.send("velm", { boardId: board.id }), 45_000, "velm iframe").catch(
          (error: unknown) => ({ ok: false, error: errorText(error) }),
        );
        await sleep(spawnedAt + 60_000 - Date.now());
        const point = pointOk("velm", await samplePoint(set, spawnedAt));
        point.note =
          "Harness-made Velm iframe (same page and handshake as the app's Velm tab), opened right after start: the shell's App runs on the preview mock, whose Velm group is off. Read at 60 s after start.";
        point.detail = { board, opened, velmStartedMs: Date.now() - spawnedAt };
        record.points.push(point);
      } catch (error) {
        record.points.push(pointNa("velm", errorText(error), "failed"));
      }
      saveSession(record);
      record.quit = await stop();
      activeTauri = null;
      clearInterval(watcher);
      saveSession(record);
      log(`${key}: done`);
      return { tail: Promise.resolve() };
    }

    await sleep(spawnedAt + 60_000 - Date.now());
    const idle = pointOk("idle60", await samplePoint(set, spawnedAt));
    record.points.push(idle);
    log(`${key}: idle60 ${(idle.sample?.totals.footprintBytes ?? 0) / 2 ** 20} MiB`);
    record.points.push(pointNa("turn", suspendedNote));
    record.points.push(pointNa("browser", suspendedNote));
    record.points.push(pointNa("velm", "See variant V (Velm opened right after start)."));
    saveSession(record);
    log(`${key}: active phase done, idle tail ${IDLE_MS / 60_000} min`);
  } catch (error) {
    record.error = errorText(error);
    log(`${key}: FAILED ${record.error}`);
    activeTauri = null;
    clearInterval(watcher);
    record.quit = await stop();
    saveSession(record);
    return { tail: Promise.resolve() };
  }
  activeTauri = null;
  const tail = (async () => {
    try {
      await sleep(IDLE_MS);
      const point = pointOk("idle10m", await samplePoint(set, spawnedAt));
      record.points.push(point);
    } catch (error) {
      record.points.push(pointNa("idle10m", errorText(error), "failed"));
    }
    clearInterval(watcher);
    record.quit = await stop();
    saveSession(record);
    log(`${key}: done`);
  })();
  return { tail };
}

// ---------------------------------------------------------------- orchestration

writeFileSync(
  join(OUT, "plan.json"),
  `${JSON.stringify({ plan: PLAN, runs: RUNS, idleMs: IDLE_MS, hiddenRuns: HIDDEN_RUNS, electron: electronPath, bFlags: B_FLAGS, bBins: B_BINS, startedAt: new Date().toISOString() }, null, 2)}\n`,
);
const tails: Array<Promise<void>> = [];
// Tauri sessions must not overlap: the shell is single-instance (tauri-plugin-single-instance), so a second shell hands
// its arguments to the first one and exits. Use --sequential for C and V.
const FIRST_REP = Number(values["first-rep"]);
for (let rep = FIRST_REP; rep < FIRST_REP + RUNS; rep += 1) {
  for (const variant of PLAN) {
    const session =
      variant === "C" || variant === "V"
        ? await tauriSession(rep, variant === "V" ? "velm" : "base")
        : await electronSession(variant, rep, "transparent");
    tails.push(session.tail);
    if (values.sequential) await session.tail;
  }
}
for (let rep = 1; rep <= HIDDEN_RUNS; rep += 1) tails.push((await electronSession("H", rep, "hidden")).tail);
await Promise.all(tails);
log(`all sessions done: ${OUT}`);
process.exit(0);
