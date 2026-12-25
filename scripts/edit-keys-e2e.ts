// The edit keys of a Mac (⌘A, ⌘C, ⌘X, ⌘V, ⌘Z) in a hidden test app. The keys go the way of a real key press: into
// the event queue of the app, through its key monitor, to the web view. The test app has a clipboard of its own
// (`shell_test_clipboard`), so the test neither reads nor changes the clipboard of the person.
//
//   CODEBOT_E2E_SHELL_BIN=<the app> bun scripts/edit-keys-e2e.ts

import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Checks } from "./account-e2e-support";
import { endApp, say, sleep, startOwner, until } from "./chat-e2e-support";
import { waitForTurn } from "./server-connection-e2e/world";

const COMPOSER = ".composer-wrap .composer-editor-surface";
const TEXT = "first line with words\nsecond line 👩‍👩‍👧 end";
const CODES: Record<string, number> = { a: 0, c: 8, v: 9, x: 7, z: 6 };

const checks = new Checks();
const runDir = await mkdtemp(join(process.env.CODEBOT_E2E_RUN_ROOT ?? tmpdir(), "edit-keys-"));
await waitForTurn(1);
const app = await startOwner(join(runDir, "app"), "http://127.0.0.1:1");
const call = <R>(source: string, arg: unknown = null) => app.steps.run<R>(source, arg, 60_000);

const clipboard = async () =>
  (await call<{ text: string }>(`async () => window.__TAURI__.core.invoke("shell_test_clipboard", {})`)).text;
const setClipboard = (text: string) =>
  call(`async (set) => window.__TAURI__.core.invoke("shell_test_clipboard", { set })`, text);
const press = async (letter: string, modifiers = ["meta"]) => {
  await call(`async (event) => window.__TAURI__.core.invoke("shell_test_input", { events: [event] })`, {
    kind: "key",
    chars: modifiers.includes("shift") ? letter.toUpperCase() : letter,
    code: CODES[letter],
    modifiers,
    queued: true,
  });
  await sleep(700);
};
const textOf = (selector: string) =>
  call<string>(
    `async (selector) => { const found = document.querySelector(selector); return found.value ?? found.innerText; }`,
    selector,
  );
const selected = () =>
  call<string>(`async () => {
    const field = document.activeElement;
    return typeof field.selectionStart === "number"
      ? field.value.slice(field.selectionStart, field.selectionEnd)
      : String(document.getSelection());
  }`);
/** Types the text as a person does, so that undo knows it. */
const type = (selector: string, text: string) =>
  call(
    `async ({ selector, text }) => {
      const field = document.querySelector(selector);
      field.focus();
      document.execCommand("selectAll");
      document.execCommand("delete");
      for (const [index, line] of text.split("\\n").entries()) {
        if (index) document.execCommand("insertLineBreak");
        document.execCommand("insertText", false, line);
      }
      return true;
    }`,
    { selector, text },
  );
const trimmed = (text: string) => text.replace(/\n+$/u, "");

/** The message box with a file chip: copy takes text and chip, cut takes them out, paste and undo bring them back. */
async function chipKeys(): Promise<void> {
  const shown = () =>
    call<{ text: string; chips: number }>(
      `async (selector) => {
        const box = document.querySelector(selector);
        return { text: box.innerText, chips: box.querySelectorAll("[contenteditable=false]").length };
      }`,
      COMPOSER,
    );
  await type(COMPOSER, "see the file ");
  await call(
    `async (selector) => {
      const clipboard = new DataTransfer();
      clipboard.items.add(new File(["some notes"], "notes.txt", { type: "text/plain" }));
      const event = new ClipboardEvent("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(event, "clipboardData", { value: clipboard });
      document.querySelector(selector).dispatchEvent(event);
      return true;
    }`,
    COMPOSER,
  );
  const before = await until("the file chip", shown, (found) => found.chips === 1, 30_000);
  await sleep(500);
  await setClipboard("before");
  await press("a");
  await press("c");
  checks.add(
    "file chip: ⌘C copies the text around it",
    (await clipboard()).includes("see the file"),
    await clipboard(),
  );
  await setClipboard("before");
  await press("a");
  await press("x");
  const cut = await shown();
  checks.add("file chip: ⌘X takes text and chip out", cut.chips === 0 && cut.text.trim() === "", cut);
  await press("v");
  await sleep(1_500);
  const back = await shown();
  checks.add("file chip: ⌘V brings both back", back.chips === 1 && back.text.includes("see the file"), {
    back,
    before,
  });
}

/** The keys in one text field: the message box or a plain input. */
async function fieldKeys(name: string, selector: string, text: string): Promise<void> {
  const check = (what: string, got: string, wanted: string) =>
    checks.add(`${name}: ${what}`, trimmed(got) === trimmed(wanted), { got, wanted });
  await type(selector, text);
  await setClipboard("before");
  await press("a");
  check("⌘A selects the text", await selected(), text);
  await press("c");
  check("⌘C copies it", await clipboard(), text);
  await setClipboard("from the clipboard");
  await press("v");
  check("⌘V right after ⌘A pastes over it", await textOf(selector), "from the clipboard");
  await type(selector, text);
  await setClipboard("before");
  await press("a");
  await press("x");
  check("⌘X copies it", await clipboard(), text);
  check("⌘X takes it out", await textOf(selector), "");
  await press("z");
  check("⌘Z brings it back", await textOf(selector), text);
  await press("z", ["meta", "shift"]);
  check("⇧⌘Z takes it out again", await textOf(selector), "");
  await press("v");
  check("⌘V pastes what was cut", await textOf(selector), text);
}

/** A terminal: ⌘A selects its text and ⌘C copies it (the terminal's selection is its own). */
async function terminalKeys(): Promise<void> {
  await until(
    "a terminal",
    () =>
      call<boolean>(`async () => {
        if (document.querySelector(".terminal-host .xterm-helper-textarea")) return true;
        document.querySelector('[aria-label="Show or hide the terminal"]')?.click();
        return false;
      }`),
    Boolean,
    60_000,
  );
  await sleep(3_000);
  const focus = () =>
    call(`async () => { document.querySelector(".terminal-host .xterm-helper-textarea").focus(); return true; }`);
  await focus();
  await setClipboard("echo codebot-terminal-words");
  await press("v");
  await sleep(1_500);
  await setClipboard("before");
  await press("a");
  await press("c");
  const got = await clipboard();
  checks.add("terminal: ⌘V pastes, ⌘A and ⌘C copy it", got.includes("codebot-terminal-words"), got.slice(0, 200));
}

async function chatText(): Promise<void> {
  const wanted = await call<string>(`async () => {
    const message = [...document.querySelectorAll("[data-selection-message-id]")].find((found) => found.textContent.includes("hello"));
    document.activeElement.blur();
    document.getSelection().selectAllChildren(message);
    return String(document.getSelection());
  }`);
  await setClipboard("before");
  await press("c");
  const got = await clipboard();
  checks.add("chat text: ⌘C copies a marked part", wanted.length > 0 && got.trim() === wanted.trim(), { got, wanted });
}

let passed = false;
try {
  if (!(await app.steps.waitForHello(120_000))) throw new Error(`The app did not start. See ${app.log}.`);
  say(`run folder ${runDir}`);
  await call(
    `async () => (await window.codebot.agent.createAgent({ name: "Keys", description: "Test", avatarSeed: "keys", avatarHue: null, avatarColor: null, initialMessage: "hello" }, "local")).id`,
  );
  await until(
    "the message box of the chat",
    () =>
      call<boolean>(
        `async (selector) => {
          if (!document.querySelector(selector)) [...document.querySelectorAll(".agent-row")].find((row) => row.textContent.includes("Keys"))?.click();
          return Boolean(document.querySelector(selector));
        }`,
        COMPOSER,
      ),
    Boolean,
  );
  await sleep(2_000);
  await checks.scenario("the message box", () => fieldKeys("message box", COMPOSER, TEXT));
  await checks.scenario("a file chip", chipKeys);
  await checks.scenario("the chat text", chatText);
  await checks.scenario("a terminal", terminalKeys);
  await checks.scenario("a text field", async () => {
    await call(
      `async () => { document.body.append(Object.assign(document.createElement("input"), { id: "plain-field" })); return true; }`,
    );
    await fieldKeys("text field", "#plain-field", "a line in a field 🙂");
  });
  passed = await checks.writeReport("edit-keys");
} catch (error) {
  say(`ERROR ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
} finally {
  await app.steps.stop().catch(() => undefined);
  const ended = new Promise((done) => app.child.once("exit", done));
  endApp(app.child);
  await Promise.race([ended, sleep(15_000)]);
  endApp(app.child, true);
}
process.exit(passed ? 0 : 1);
