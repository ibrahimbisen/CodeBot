// BOOT scenario (owner BOOT, 69bec9a41:docs/rust-migration/status/integration-health.md "BOOT"): a set-up profile loads past
// the "Connecting…" notice to the main view. Saves the setup (as `boot` does), reloads the page so the renderer reads
// it at its start, then waits until the workspace shows with no connection notice and no first-run screen. Compared
// with the Electron flags-off run. Only with CODEBOT_E2E_BOOT=1; run alone (it changes the setup of the profile):
// `CODEBOT_E2E_BOOT=1 CODEBOT_E2E_DATA_DIR=boot e2e/run.sh --tauri-only --tauri-mode app --run-id bootN
//  --tauri-scenarios boot-main`.
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { call } from "../harness/codebot";
import { type Json, type PageLike, type Scenario, type ScenarioReturn, until } from "../harness/scenario";

const FAKE_MODEL = "gpt-5.5";
const MAIN_VIEW_MS = 60_000;
const DRIVER_BACK_MS = 15_000;
const WORKSPACE_READY = "startup: the renderer reports the workspace ready";

interface ViewState {
  [key: string]: Json;
  href: string;
  codebot: boolean;
  appWindow: boolean;
  notice: boolean;
  noticeText: string;
  firstRun: boolean;
  contentHidden: boolean;
  text: string;
}

interface ServerRow {
  kind?: string;
  state?: string;
  active?: boolean;
}

async function viewState(page: PageLike): Promise<ViewState> {
  return page.evaluate(
    () => ({
      href: location.href,
      codebot: Boolean(window.codebot),
      appWindow: document.querySelector(".app-window") !== null,
      notice: document.querySelector(".server-connection-notice") !== null,
      noticeText: (document.querySelector<HTMLElement>(".server-connection-notice")?.innerText ?? "")
        .replace(/\s+/gu, " ")
        .trim()
        .slice(0, 200),
      firstRun: (document.body?.innerText ?? "").includes("Build your AI team."),
      contentHidden: document.querySelector<HTMLElement>(".server-connection-content")?.hidden === true,
      text: (document.body?.innerText ?? "").replace(/\s+/gu, " ").trim().slice(0, 300),
    }),
    null,
  );
}

interface WorkspaceShape {
  [key: string]: Json;
  buttonLabels: string[];
  hasSidebar: boolean;
  hasComposer: boolean;
}

/** The main view's own parts: sorted distinct button labels (aria-label, else the text) of the app window. */
async function workspaceShape(page: PageLike): Promise<WorkspaceShape> {
  return page.evaluate(() => {
    const root = document.querySelector(".app-window");
    const labels = new Set<string>();
    for (const button of Array.from(root?.querySelectorAll("button") ?? [])) {
      const label = (button.getAttribute("aria-label") ?? button.textContent ?? "").replace(/\s+/gu, " ").trim();
      if (label && label.length <= 40) labels.add(label);
    }
    return {
      buttonLabels: [...labels].sort().slice(0, 60),
      hasSidebar: root?.querySelector("nav, aside, [class*=sidebar]") != null,
      hasComposer: root?.querySelector("textarea, [contenteditable=true]") != null,
    };
  }, null);
}

/** The "workspace ready" lines of the Tauri shell's log; null without that log (the Electron run). */
function readyLines(log: string): number | null {
  if (!existsSync(log)) return null;
  return readFileSync(log, "utf8").split(WORKSPACE_READY).length - 1;
}

/** `work`, or null when it has not answered in `ms` (its later failure is ignored). */
function withTimeout<T>(work: Promise<T>, ms: number): Promise<T | null> {
  work.catch(() => undefined);
  return Promise.race([work, new Promise<null>((done) => setTimeout(() => done(null), ms))]);
}

const mainView = (state: ViewState) =>
  state.codebot && state.appWindow && !state.notice && !state.firstRun && !state.contentHidden;

export const bootMain: Scenario = {
  id: "boot-main",
  phase: "first",
  title: "A set-up profile loads past Connecting… to the main view (setup saved, page reloaded)",
  async run(context): Promise<ScenarioReturn> {
    const before = await viewState(context.page);
    // The setup file is written before the agent part of the save; a failed save is kept in the outcome and the run
    // goes on, so that a later stop of the start shows too.
    const saveError = await call(context.page, "saveSetup", { preferredProvider: "codex", preferredModel: FAKE_MODEL })
      .then(() => null)
      .catch((error: unknown) => (error instanceof Error ? error.message : String(error)).replace(/\n@.*$/su, ""));
    const setup = await call<{ completed?: boolean }>(context.page, "getSetupState");
    const servers = await call<ServerRow[]>(context.page, "servers.list");
    const local = servers.find((server) => server.kind === "local") ?? null;
    // The Tauri shell's own log (beside the fake Codex log); none in the Electron run.
    const shellLog = join(dirname(context.codexLog), "shell.log");
    const readyBefore = readyLines(shellLog);
    // The renderer reads the setup at its start: reload it (after this step answers).
    await context.page.evaluate(() => {
      setTimeout(() => location.reload(), 100);
      return null;
    }, null);
    await new Promise((done) => setTimeout(done, 1_500));
    const started = Date.now();
    const seen: string[] = [];
    let last: ViewState | null = null;
    let reached = false;
    let source = "page";
    const first = await withTimeout(viewState(context.page), DRIVER_BACK_MS);
    if (first === null && readyBefore !== null) {
      // The shell runs the harness's page script once (`SPIKE_EVAL_FILE`, first load only), so after the reload no
      // step answers: the shell's "workspace ready" line (the renderer's `reportWorkspaceReady`) is the sign.
      source = "shell-log";
      try {
        await until(
          "the renderer reports the workspace ready again",
          async () => readyLines(shellLog) ?? 0,
          (count) => count > readyBefore,
          MAIN_VIEW_MS,
          500,
        );
        reached = true;
      } catch (error) {
        context.note(error instanceof Error ? error.message : String(error));
      }
    } else {
      try {
        last = await until(
          "the main view with no connection notice",
          async () => {
            const state = await viewState(context.page);
            const label = state.notice ? `notice: ${state.noticeText}` : state.firstRun ? "first run" : "other";
            if (seen.at(-1) !== label) seen.push(label);
            last = state;
            return state;
          },
          mainView,
          MAIN_VIEW_MS,
          500,
        );
        reached = true;
      } catch (error) {
        context.note(error instanceof Error ? error.message : String(error));
      }
    }
    // Past first-run: what the main view shows (the labels of its buttons, a part of the page both sides share), so
    // that a view that loads but is empty or different shows as a difference to Electron.
    const workspace = reached ? await withTimeout(workspaceShape(context.page), DRIVER_BACK_MS) : null;
    return {
      outcome: {
        workspace,
        saveError,
        setupCompleted: setup.completed === true,
        mainView: reached,
        localServer: local
          ? { kind: local.kind ?? null, state: local.state ?? null, active: local.active ?? null }
          : null,
      },
      evidence: {
        source,
        before,
        after: last,
        seen,
        msToMainView: reached ? Date.now() - started : null,
        pageErrors: context.app.pageErrors.slice(0, 10),
      },
    };
  },
};

export const BOOT_SCENARIOS: Scenario[] = [bootMain];
