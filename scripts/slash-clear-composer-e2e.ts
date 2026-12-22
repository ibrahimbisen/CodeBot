import type { ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { SHELL, say, sleep, startOwner, until } from "./chat-e2e-support";

const RELEASE_SWITCHES = {
  CODEBOT_TAURI_MIGRATE: "1",
  CODEBOT_TAURI_LIVE_PAGES: "1",
  CODEBOT_TAURI_PROTOCOLS: "1",
  CODEBOT_RUST_TEAM_WEBRTC: "1",
};
const REPLY = "E2E claude reply:";
const AGENT_NAME = "Composer Clear";
const REPORT_DIR = resolve(import.meta.dirname, "../.codebot-build/slash-clear-composer-e2e");
const EDITOR = '.composer-editor-surface[role="textbox"]';
const SURFACES = {
  main: `.composer-wrap:not([inert]) ${EDITOR}`,
  thread: `.agent-thread-composer ${EDITOR}`,
  side: `#side-thread-panel ${EDITOR}`,
};
type Surface = keyof typeof SURFACES;
type Caret = "start" | "middle" | "end";
type Trigger = "enter" | "button";

interface Snapshot {
  activeTurnId: string | null;
  messages: { text: string; status: string; itemType?: string; author: string }[];
}

const results: { label: string; ok: boolean; detail: string }[] = [];
const check = (label: string, ok: boolean, detail = "") => {
  say(`${ok ? "PASS" : "FAIL"} ${label}${ok ? "" : ` ${detail}`}`);
  results.push({ label, ok, detail });
};

const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "slash-clear-composer-"));
say(`run folder ${runDir}`);
let owner: ChildProcess | undefined;

const promptTexts = (): string[] => {
  const file = join(runDir, "owner", "claude.jsonl.prompts");
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => String(JSON.parse(line).prompt));
};

const TYPE = `async ({ selector, text }) => {
  const field = document.querySelector(selector);
  if (!field) throw new Error("no editor " + selector);
  field.focus();
  const all = document.createRange();
  all.selectNodeContents(field);
  getSelection().removeAllRanges();
  getSelection().addRange(all);
  document.execCommand("insertText", false, text);
  await new Promise((done) => setTimeout(done, 300));
  return field.textContent;
}`;

const SUBMIT = `async ({ selector, caret, trigger }) => {
  const field = document.querySelector(selector);
  const node = document.createTreeWalker(field, NodeFilter.SHOW_TEXT).nextNode();
  const offset = caret === "start" ? 0 : caret === "middle" ? 3 : node.length;
  getSelection().collapse(node, offset);
  await new Promise((done) => setTimeout(done, 200));
  if (trigger === "enter")
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true, cancelable: true }));
  else {
    const button = field.closest("form, .composer").querySelector(".voice-button");
    if (button.disabled) throw new Error("send is disabled");
    button.click();
  }
  await new Promise((done) => setTimeout(done, 700));
  const keep = [...document.querySelectorAll("[role=dialog] button, [role=alertdialog] button")].find((item) => item.textContent.startsWith("Keep "));
  if (keep) {
    keep.click();
    await new Promise((done) => setTimeout(done, 700));
  }
  const selection = getSelection();
  const before = document.createRange();
  before.setStart(field, 0);
  if (field.contains(selection.anchorNode)) before.setEnd(selection.anchorNode, selection.anchorOffset);
  const shown = document.querySelector(selector);
  return {
    text: shown ? shown.textContent : null,
    caret: before.toString().length,
    toasts: [...document.querySelectorAll("[data-sonner-toast]")].map((toast) => toast.textContent),
  };
}`;

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  const app = await startOwner(join(runDir, "owner"), "http://127.0.0.1:9", SHELL, RELEASE_SWITCHES);
  owner = app.child;
  try {
    if (!(await app.steps.waitForHello(180_000))) throw new Error(`The page did not start. See ${app.log}.`);
    const call = <R>(source: string, arg?: unknown) => app.steps.run<R>(source, arg ?? null, 90_000);
    const agent = await call<{ id: string }>(
      `async (name) => window.codebot.agent.createAgent({ name, description: "E2E", avatarSeed: "e2e-composer", avatarHue: null, initialMessage: "first message", provider: "claude", model: "claude-haiku-5-5" })`,
      AGENT_NAME,
    );
    const readMain = () => call<Snapshot>(`async (id) => window.codebot.agent.readConversation(id)`, agent.id);
    const replies = (snapshot: Snapshot) =>
      snapshot.messages.filter((message) => message.text.includes(REPLY) && message.status !== "streaming").length;
    const markers = (snapshot: Snapshot) =>
      snapshot.messages.filter((message) => message.itemType === "context-reset").length;
    await until("the first reply", readMain, (value) => value.activeTurnId === null && replies(value) >= 1);
    const task = await call<{ id: string }>(
      `async (id) => window.codebot.agent.startTask({ agentId: id, text: "thread message", clientMessageId: crypto.randomUUID() })`,
      agent.id,
    );
    const readTask = () =>
      call<Snapshot>(`async (input) => window.codebot.agent.readTask(input)`, { agentId: agent.id, taskId: task.id });
    await until("the thread reply", readTask, (value) => value.activeTurnId === null && replies(value) >= 1);

    await until(
      "the agent row",
      () =>
        call<boolean>(
          `async (name) => {
            const row = [...document.querySelectorAll("button, a, [role=button], [role=treeitem], [role=option]")].find((item) => item.getClientRects().length && item.textContent.includes(name) && !item.closest(".conversation-header"));
            row?.click();
            await new Promise((done) => setTimeout(done, 800));
            return Boolean(document.querySelector(".composer-editor-surface")) && Boolean(document.querySelector(".agent-threads-tab"));
          }`,
          AGENT_NAME,
        ),
      Boolean,
    );

    const exercise = async (surface: Surface, read: () => Promise<Snapshot>) => {
      const selector = SURFACES[surface];
      const type = (text: string) => call<string>(TYPE, { selector, text });
      const submit = (caret: Caret, trigger: Trigger) =>
        call<{ text: string | null; caret: number; toasts: string[] }>(SUBMIT, { selector, caret, trigger });
      const sendMessage = async (text: string) => {
        const count = replies(await read());
        await type(text);
        const state = await submit("end", "enter");
        const sent = await until(
          `${surface}: the reply to ${text}`,
          read,
          (value) => value.activeTurnId === null && replies(value) > count,
          30_000,
        ).then(
          () => true,
          () => false,
        );
        check(`${surface}: the message "${text}" sends`, sent, JSON.stringify(state));
      };
      for (const trigger of ["enter", "button"] as const)
        for (const caret of ["start", "middle", "end"] as const) {
          await sendMessage(`${surface} ${trigger} ${caret}`);
          const before = markers(await read());
          await type("/clear");
          const state = await submit(caret, trigger);
          const after = markers(await read());
          check(
            `${surface}: /clear with ${trigger}, caret at the ${caret}`,
            after === before + 1 && state.text === "",
            JSON.stringify({ ...state, before, after }),
          );
        }
      await sendMessage("/review the code");
      const count = replies(await read());
      const before = markers(await read());
      await type("[claude slow] work");
      await submit("end", "enter");
      await until(`${surface}: the slow turn runs`, read, (value) => value.activeTurnId !== null, 30_000);
      await type("/clear");
      const busy = await submit("start", "enter");
      check(
        `${surface}: /clear during a turn keeps the text and says why`,
        busy.text === "/clear" && busy.toasts.some((toast) => toast.includes("Wait for the active turn")),
        JSON.stringify(busy),
      );
      await until(
        `${surface}: the slow turn ends`,
        read,
        (value) => value.activeTurnId === null && replies(value) > count,
        60_000,
      );
      const retried = await submit("start", "enter");
      check(
        `${surface}: the same /clear runs after the turn`,
        retried.text === "" && markers(await read()) === before + 1,
        JSON.stringify(retried),
      );
    };

    await exercise("main", readMain);
    await call(
      `async (id) => { document.querySelector('.agent-threads-tab[data-thread-id="' + id + '"]').click(); await new Promise((done) => setTimeout(done, 800)); }`,
      task.id,
    );
    await exercise("thread", readTask);
    await call(
      `async (id) => {
        const tab = document.querySelector('.agent-threads-tab[data-thread-id="' + id + '"]');
        tab.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 300, clientY: 20 }));
        await new Promise((done) => setTimeout(done, 600));
        const item = [...document.querySelectorAll(".agent-threads-tab-menu [role=menuitem]")].find((entry) => entry.querySelector(".lucide-panel-right"));
        if (!item) throw new Error("no side item");
        for (const type of ["pointerdown", "pointerup", "click"]) item.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, button: 0, pointerType: "mouse" }));
        await new Promise((done) => setTimeout(done, 1200));
      }`,
      task.id,
    );
    await exercise("side", readTask);
    check("/clear never reached Claude", !promptTexts().some((text) => text.trim() === "/clear"));
  } finally {
    await app.steps.stop();
  }
}

try {
  await main();
} catch (error) {
  check("the script ran to the end", false, error instanceof Error ? error.message : String(error));
} finally {
  const pid = owner?.pid;
  if (pid) {
    const stop = (signal: NodeJS.Signals | 0) => {
      try {
        process.kill(-pid, signal);
        return true;
      } catch {
        return false;
      }
    };
    stop("SIGTERM");
    for (let tries = 0; tries < 20 && stop(0); tries += 1) await sleep(500);
    stop("SIGKILL");
  }
}
const failed = results.filter((result) => !result.ok).length;
mkdirSync(REPORT_DIR, { recursive: true });
writeFileSync(join(REPORT_DIR, "report.json"), `${JSON.stringify({ failed, results }, null, 2)}\n`);
say(`slash-clear composer e2e: ${results.length - failed} pass, ${failed} fail`);
process.exit(failed === 0 ? 0 : 1);
