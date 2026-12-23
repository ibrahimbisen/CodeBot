import type { ChildProcess } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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
  // A person who puts the caret in the text clicks there; the click opens the command menu as in the app.
  if (caret !== "end") field.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  await new Promise((done) => setTimeout(done, 300));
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

const CARD = `async ({ selector, clicks }) => {
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));
  const trigger = document.querySelector(selector).closest("form, .composer").querySelector(".context-meter-trigger");
  if (!trigger) return { ring: false };
  if (!document.querySelector(".context-meter-popover")) {
    trigger.click();
    await wait(700);
  }
  const card = () => document.querySelector(".context-meter-popover");
  const row = () => [...(card()?.querySelectorAll(".context-meter-action") ?? [])].find((item) => item.textContent.startsWith("Compact"));
  for (let index = 0; index < clicks; index += 1) row().click();
  if (clicks) await wait(400);
  return {
    rows: [...(card()?.querySelectorAll(".context-meter-action") ?? [])].map((item) => item.textContent),
    ring: true,
    row: row()?.textContent ?? null,
    disabled: row()?.disabled ?? null,
    title: row()?.title ?? null,
    notes: [...(card()?.querySelectorAll("p.context-meter-note") ?? [])].map((note) => note.textContent),
    percent: card()?.querySelector(".context-meter-percent")?.textContent ?? null,
    notice: document.querySelector(".context-compaction-notice")?.textContent ?? null,
  };
}`;

interface Card {
  rows: string[];
  ring: boolean;
  row: string | null;
  disabled: boolean | null;
  title: string | null;
  notes: string[];
  percent: string | null;
  notice: string | null;
}

// One Escape for the open card or dialog. With nothing open, Escape would close the side panel.
const CLOSE_OVERLAYS = `async () => {
  const open = document.querySelector(".context-meter-popover, [role=dialog]");
  if (!open) return;
  const target = open.contains(document.activeElement) ? document.activeElement : open;
  target.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true, cancelable: true }));
  await new Promise((done) => setTimeout(done, 800));
}`;

const CLEAR_TOASTS = `async () => {
  for (const toast of document.querySelectorAll("[data-sonner-toast]")) toast.remove();
}`;

const MENU = `async ({ selector }) => {
  const names = [...document.querySelectorAll("[role=listbox] [role=option]")].map((item) => item.textContent);
  return names;
}`;

const DIALOG = `async () => document.querySelector("[role=dialog]:not(.context-meter-popover)")?.textContent ?? null`;

const compactPrompts = () => promptTexts().filter((text) => text.trim() === "/compact").length;
const claudeFlag = (name: string) => join(runDir, "owner", `claude.jsonl.${name}`);
const codexCompactions = () => {
  const file = join(runDir, "owner", "codex.jsonl");
  if (!existsSync(file)) return 0;
  return readFileSync(file, "utf8")
    .split("\n")
    .filter((line) => line.includes('"compacted"')).length;
};

async function main(): Promise<void> {
  if (!existsSync(SHELL)) throw new Error(`No shell binary at ${SHELL}.`);
  mkdirSync(join(runDir, "owner"), { recursive: true });
  writeFileSync(claudeFlag("commands"), "");
  const app = await startOwner(join(runDir, "owner"), "http://127.0.0.1:9", SHELL, {
    ...RELEASE_SWITCHES,
    CODEBOT_E2E_CODEX_LOG: join(runDir, "owner", "codex.jsonl"),
  });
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

    const snapshot = async (name: string) => {
      await sleep(600);
      const saved = await call<{ file: string }>(
        `(name) => window.__TAURI__.core.invoke("shell_test_snapshot", { name })`,
        name,
      ).catch((error: Error) => {
        say(`no snapshot ${name}: ${error.message}`);
        return null;
      });
      mkdirSync(REPORT_DIR, { recursive: true });
      if (saved && existsSync(saved.file)) copyFileSync(saved.file, join(REPORT_DIR, `${name}.png`));
    };
    const appearance = async (value: "light" | "dark") => {
      await call(
        `async (appearance) => { await window.codebot.setAppAppearancePreference({ appearance, palette: null }); }`,
        value,
      );
      await sleep(700);
    };
    const exerciseCompact = async (surface: Surface, read: () => Promise<Snapshot>) => {
      const selector = SURFACES[surface];
      const type = (text: string) => call<string>(TYPE, { selector, text });
      const submit = (caret: Caret, trigger: Trigger) =>
        call<{ text: string | null; caret: number; toasts: string[] }>(SUBMIT, { selector, caret, trigger });
      const card = (clicks = 0) => call<Card>(CARD, { selector, clicks });
      const close = () => call(CLOSE_OVERLAYS);
      const idle = () => until(`${surface}: idle`, read, (value) => value.activeTurnId === null, 60_000);
      const settle = async () => {
        await sleep(2_500);
        await idle();
      };
      const message = async (text: string) => {
        const count = replies(await read());
        await type(text);
        await submit("end", "enter");
        await until(
          `${surface}: the reply to ${text}`,
          read,
          (value) => value.activeTurnId === null && replies(value) > count,
          30_000,
        ).catch((error: Error) => check(`${surface}: "${text}" sends`, false, error.message));
      };
      const kept = (state: { text: string | null; caret: number; toasts: string[] }, text: string, reason: string) =>
        state.text === text && state.caret === text.length && state.toasts.some((toast) => toast.includes(reason));

      if (surface === "main") await appearance("light");
      await message(`${surface} before compact`);
      for (const trigger of ["enter", "button"] as const)
        for (const caret of ["start", "middle", "end"] as const) {
          await call(CLEAR_TOASTS);
          const before = compactPrompts();
          await type("/compact");
          const state = await submit(caret, trigger);
          await settle();
          check(
            `${surface}: /compact with ${trigger}, caret at the ${caret}`,
            compactPrompts() === before + 1 && state.text === "",
            JSON.stringify({ ...state, before, after: compactPrompts() }),
          );
          await close();
        }
      const count = replies(await read());
      await call(CLEAR_TOASTS);
      await type("[claude slow] work");
      await submit("end", "enter");
      await until(`${surface}: the slow turn runs`, read, (value) => value.activeTurnId !== null, 30_000);
      const before = compactPrompts();
      await type("/compact");
      const busy = await submit("start", "enter");
      check(
        `${surface}: /compact during a turn keeps the text, caret at the end, and says why`,
        kept(busy, "/compact", "Wait for the active turn") && compactPrompts() === before,
        JSON.stringify(busy),
      );
      await type("keep this draft");
      const blocked = await card();
      check(
        `${surface}: the Compact button is off during a turn and says why`,
        blocked.disabled === true && blocked.notes.some((note) => note.includes("Wait for the active turn")),
        JSON.stringify(blocked),
      );
      if (surface === "main") await snapshot("disabled-light");
      await close();
      await until(
        `${surface}: the slow turn ends`,
        read,
        (value) => value.activeTurnId === null && replies(value) > count,
        60_000,
      );
      await sleep(1_000);
      const ready = await card();
      check(
        `${surface}: the context card offers Compact`,
        ready.row === "Compact" && ready.disabled === false,
        JSON.stringify(ready),
      );
      const expected = surface === "main" ? "Compact,Clear screen,New chat" : "Compact,Clear screen";
      check(`${surface}: the card rows are in order`, ready.rows.join() === expected, ready.rows.join());
      if (surface === "main") {
        await snapshot("normal-light");
        await close();
        await appearance("dark");
        await card();
        await snapshot("normal-dark");
      }
      writeFileSync(claudeFlag("slow-compact"), "");
      const started = compactPrompts();
      const running = await card(2);
      check(
        `${surface}: the Compact button shows "Compacting…" and starts once`,
        running.disabled === true && (running.row ?? "").startsWith("Compacting") && compactPrompts() === started + 1,
        JSON.stringify({ ...running, started, now: compactPrompts() }),
      );
      if (surface === "main") await snapshot("running-dark");
      if (surface === "main") {
        await close();
        await appearance("light");
        await card();
        await snapshot("running-light");
      }
      rmSync(claudeFlag("slow-compact"), { force: true });
      await sleep(8_000);
      await idle();
      const done = await card();
      check(
        `${surface}: the button is ready again and the numbers are new`,
        done.row === "Compact" && done.disabled === false && done.percent !== ready.percent,
        JSON.stringify({ done, before: ready.percent }),
      );
      const draft = await call<string>(`async (selector) => document.querySelector(selector).textContent`, selector);
      check(`${surface}: the button does not touch the message box`, draft === "keep this draft", draft);
      await close();
      writeFileSync(claudeFlag("fail-compact"), "");
      await card(1);
      await sleep(4_000);
      await idle();
      const failed = await card();
      check(
        `${surface}: a failed compaction says so`,
        failed.notes.some((note) => note.includes("Could not compact")),
        JSON.stringify(failed),
      );
      if (surface === "main") {
        await snapshot("failure-light");
        await close();
        await appearance("dark");
        await card();
        await snapshot("failure-dark");
        await close();
        await appearance("light");
      }
      await close();
      rmSync(claudeFlag("fail-compact"), { force: true });

      for (const text of ["/context", "/review the code", "/my-skill", "/unknown-command with words"])
        await message(text);
      await call(CLEAR_TOASTS);
      await type("/");
      const offered = await call<string[]>(MENU, { selector });
      say(`${surface} menu: ${offered.join(" | ")}`);
      await type("/model");
      await submit("end", "button");
      const byButton = await call<string | null>(DIALOG);
      check(`${surface}: /model with the send button opens the model screen`, byButton !== null, String(byButton));
      await close();
      await type("/effort");
      await submit("end", "enter");
      const byEnter = await call<string | null>(DIALOG);
      check(`${surface}: /effort with Enter opens the effort screen`, byEnter !== null, String(byEnter));
      await close();
      if (surface === "side") {
        await call(CLEAR_TOASTS);
        await type("/btw what is this");
        const asked = await submit("end", "enter");
        check(
          "side: /btw says why it cannot run here",
          kept(asked, "/btw what is this", "You cannot run /btw"),
          JSON.stringify(asked),
        );
      }
      for (const alias of ["/new", "/reset"]) {
        await message(`${surface} before ${alias}`);
        const marked = markers(await read());
        await type(alias);
        const state = await submit("end", "enter");
        check(
          `${surface}: ${alias} starts a new chat context`,
          state.text === "" && markers(await read()) === marked + 1,
          JSON.stringify(state),
        );
      }
      await call(CLEAR_TOASTS);
      await type("/compact");
      const empty = await submit("end", "enter");
      check(
        `${surface}: /compact with nothing to compact keeps the text and says why`,
        kept(empty, "/compact", "compact"),
        JSON.stringify(empty),
      );
      await type("");
    };

    const sideQuestion = async (surface: Surface) => {
      const selector = SURFACES[surface];
      await call<string>(TYPE, { selector, text: "/btw what is this" });
      const asked = await call<{ text: string | null; toasts: string[] }>(SUBMIT, {
        selector,
        caret: "end",
        trigger: "enter",
      });
      check(`${surface}: /btw asks the side question`, asked.text === "", JSON.stringify(asked));
    };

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
    await exerciseCompact("main", readMain);
    await call(
      `async (id) => { document.querySelector('.agent-threads-tab[data-thread-id="' + id + '"]').click(); await new Promise((done) => setTimeout(done, 800)); }`,
      task.id,
    );
    await exercise("thread", readTask);
    await exerciseCompact("thread", readTask);
    await sideQuestion("thread");
    // The side question takes the side panel and the room of the thread tabs; Escape closes it.
    await until(
      "the thread tabs after the side question",
      () =>
        call<boolean>(
          `async (id) => {
            if (document.querySelector('.agent-threads-tab[data-thread-id="' + id + '"]')) return true;
            (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true, cancelable: true }));
            await new Promise((done) => setTimeout(done, 800));
            return false;
          }`,
          task.id,
        ),
      Boolean,
      15_000,
    ).catch(async () => {
      const left = await call<string>(
        `async () => [...document.querySelectorAll("button")].filter((item) => item.getClientRects().length).map((item) => item.getAttribute("aria-label")).filter(Boolean).join(" / ")`,
      );
      check("the thread tabs after the side question", false, left);
    });
    await call(
      `async (id) => {
        const tab = document.querySelector('.agent-threads-tab[data-thread-id="' + id + '"]');
        if (!tab)
          throw new Error("no tab; tabs: " + [...document.querySelectorAll(".agent-threads-tab")].map((entry) => entry.dataset.threadId + ":" + entry.textContent).join(", ") + "; dialogs: " + document.querySelector("[role=dialog]")?.textContent);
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
    await exerciseCompact("side", readTask);

    await call(CLOSE_OVERLAYS);
    await call(
      `async () => { document.querySelector('.agent-threads-tab[data-thread-id="main"]')?.click(); await new Promise((done) => setTimeout(done, 800)); }`,
    );
    await sideQuestion("main");

    // The dock, the phone and the web send `/compact` as a message; the host compacts.
    const viaMessage = (taskId?: string) =>
      call<string>(
        `async (input) => window.codebot.agent.sendMessage({ ...input, text: "/compact", attachmentDraftIds: [], clientMessageId: crypto.randomUUID() }).then(() => "ok", (error) => String(error.message ?? error))`,
        { agentId: agent.id, ...(taskId ? { taskId } : {}) },
      );
    for (const [label, taskId, read] of [
      ["dock host path, main chat", undefined, readMain],
      ["dock host path, thread", task.id, readTask],
    ] as const) {
      await call(
        `async (input) => window.codebot.agent.sendMessage({ ...input, text: "fill the context", attachmentDraftIds: [], clientMessageId: crypto.randomUUID() })`,
        { agentId: agent.id, ...(taskId ? { taskId } : {}) },
      );
      await sleep(1_000);
      await until(`${label}: idle`, read, (value) => value.activeTurnId === null, 30_000);
      const before = compactPrompts();
      const answer = await viaMessage(taskId);
      await sleep(3_000);
      check(`${label}: /compact compacts`, answer === "ok" && compactPrompts() === before + 1, answer);
    }

    const codex = await call<{ id: string }>(
      `async (name) => window.codebot.agent.createAgent({ name, description: "E2E", avatarSeed: "e2e-codex", avatarHue: null, initialMessage: "first message", provider: "codex", model: "gpt-5.5" })`,
      "Composer Codex",
    );
    const readCodex = () => call<Snapshot>(`async (id) => window.codebot.agent.readConversation(id)`, codex.id);
    await sleep(2_000);
    await until("codex: the first turn", readCodex, (value) => value.activeTurnId === null, 30_000);
    await call(
      `async (name) => {
        const row = [...document.querySelectorAll("button, a, [role=button], [role=treeitem], [role=option]")].find((item) => item.getClientRects().length && item.textContent.includes(name) && !item.closest(".conversation-header"));
        row?.click();
        await new Promise((done) => setTimeout(done, 1500));
      }`,
      "Composer Codex",
    );
    const selector = SURFACES.main;
    const submitCodex = async (text: string, trigger: Trigger = "enter") => {
      await call(CLEAR_TOASTS);
      await call<string>(TYPE, { selector, text });
      return call<{ text: string | null; caret: number; toasts: string[] }>(SUBMIT, {
        selector,
        caret: "end",
        trigger,
      });
    };
    await call<string>(TYPE, { selector, text: "/" });
    say(`codex menu: ${(await call<string[]>(MENU, { selector })).join(" | ")}`);
    const compacted = codexCompactions();
    const codexCompact = await submitCodex("/compact", "button");
    await sleep(3_000);
    check(
      "codex: /compact compacts",
      codexCompact.text === "" && codexCompactions() === compacted + 1,
      JSON.stringify(codexCompact),
    );
    for (const text of ["/status", "/diff", "/skills"]) {
      const state = await submitCodex(text);
      check(
        `codex: ${text} is refused with a reason`,
        state.text === text && state.caret === text.length && state.toasts.some((toast) => toast.includes("terminal")),
        JSON.stringify(state),
      );
    }
    await submitCodex("/model", "button");
    const codexModel = await call<string | null>(DIALOG);
    check("codex: /model opens the model screen", codexModel !== null, String(codexModel));
    await call(CLOSE_OVERLAYS);
    for (const text of ["/review", "/init"]) {
      const count = (await readCodex()).messages.length;
      const state = await submitCodex(text);
      await sleep(2_000);
      check(
        `codex: ${text} sends`,
        state.text === "" && (await readCodex()).messages.length > count,
        JSON.stringify(state),
      );
    }
    const codexNew = await submitCodex("/new");
    await sleep(1_000);
    check(
      "codex: /new starts a new chat context",
      codexNew.text === "" && markers(await readCodex()) === 1,
      JSON.stringify(codexNew),
    );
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
