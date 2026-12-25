// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles and parsed fixtures: the stubs hold only the members the test reads.
// biome-ignore-all lint/plugin: test doubles carry generic JSON payloads.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

const SOURCE = readFileSync(join(__dirname, "../../src/features/app_input.js"), "utf8");
const TRUST = "const trusted = (event) => event.isTrusted;";
const TOP = "window.top !== window || ";

type FrameWindow = Window & typeof globalThis;

interface Page {
  window: FrameWindow;
  document: Document;
  sent: Array<Record<string, unknown>>;
  key: (type: "keydown" | "keyup", init: KeyboardEventInit, target?: EventTarget) => KeyboardEvent;
  rightClick: (target: Element, init?: MouseEventInit) => MouseEvent;
  settle: () => Promise<void>;
}

function page(mac: boolean, body = "", reportsInput = false): Page {
  expect(SOURCE).toContain(TRUST);
  expect(SOURCE).toContain(TOP);
  const frame = document.createElement("iframe");
  document.body.append(frame);
  const window = frame.contentWindow as FrameWindow;
  window.document.head.innerHTML = '<base href="tauri://localhost/">';
  window.document.body.innerHTML = body;
  Object.defineProperty(window.HTMLElement.prototype, "isContentEditable", {
    configurable: true,
    get(this: HTMLElement) {
      return this.closest('[contenteditable="true"], [contenteditable=""]') !== null;
    },
  });
  const sent: Array<Record<string, unknown>> = [];
  Object.assign(window, {
    __TAURI_INTERNALS__: {
      invoke: (command: string, payload: { channel: string; args: Array<Record<string, unknown>> }) => {
        expect(command).toBe("ipc_invoke");
        expect(payload.channel).toBe("shell:app-input");
        if (payload.args[0].kind !== "focus") sent.push(payload.args[0]);
        return Promise.resolve(null);
      },
    },
  });
  const script = SOURCE.replace("__CODEBOT_MAC__", String(mac))
    .replace("__CODEBOT_REPORTS_INPUT__", String(reportsInput))
    .replace(TRUST, "const trusted = (event) => event.__trusted === true;")
    .replace(TOP, "");
  window.eval(script);
  const trust = <T extends Event>(event: T): T => {
    Object.defineProperty(event, "__trusted", { value: true });
    return event;
  };
  return {
    window,
    document: window.document,
    sent,
    key(type, init, target = window.document.activeElement ?? window.document.body) {
      const event = trust(new window.KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }));
      target.dispatchEvent(event);
      return event;
    },
    rightClick(target, init = {}) {
      const event = trust(
        new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, composed: true, ...init }),
      );
      target.dispatchEvent(event);
      return event;
    },
    settle: () => new Promise((resolve) => window.setTimeout(resolve, 5)),
  };
}

describe("the app input script", () => {
  it("tells the shell of the user's input, at most once in a while", () => {
    const app = page(false, "", true);
    app.key("keydown", { key: "a" });
    app.key("keydown", { key: "b" });
    expect(app.sent.filter((value) => value.kind === "input")).toHaveLength(1);
  });

  it("runs once and only in the top frame", () => {
    const app = page(true);
    app.window.eval(
      SOURCE.replace("__CODEBOT_MAC__", "true").replace("__CODEBOT_REPORTS_INPUT__", "true").replace(TOP, ""),
    );
    const event = app.key("keydown", { key: "F12" });
    expect(event.defaultPrevented).toBe(true);
    expect(app.sent).toEqual([{ kind: "devtools" }]);
  });

  it("undoes and redoes in a text field on a Mac, after the page had its chance", () => {
    const app = page(true, '<textarea></textarea><textarea id="own"></textarea><button>x</button>');
    const run: string[] = [];
    app.document.execCommand = (command: string) => run.push(command) > 0;
    const field = app.document.querySelector("textarea");
    field?.focus();
    expect(app.key("keydown", { key: "z", code: "KeyZ", metaKey: true }).defaultPrevented).toBe(true);
    app.key("keydown", { key: "z", code: "KeyZ", metaKey: true, shiftKey: true });
    app.key("keydown", { key: "y", code: "KeyY", metaKey: true });
    app.key("keydown", { key: "я", code: "KeyZ", metaKey: true });
    expect(run).toEqual(["undo", "redo", "redo", "undo"]);
    const own = app.document.querySelector("#own");
    own?.addEventListener("keydown", (event) => event.preventDefault());
    app.key("keydown", { key: "z", code: "KeyZ", metaKey: true }, own ?? undefined);
    app.document.querySelector("button")?.focus();
    app.key("keydown", { key: "z", code: "KeyZ", metaKey: true });
    expect(run).toHaveLength(4);
  });

  it("selects all of a terminal with its own command, on a Mac only", () => {
    const body = '<div class="terminal-host"><textarea></textarea></div>';
    for (const mac of [true, false]) {
      const app = page(mac, body);
      const asked: unknown[] = [];
      app.document.querySelector(".terminal-host")?.addEventListener("codebot-terminal-command", (event) => {
        asked.push((event as CustomEvent).detail);
      });
      app.document.querySelector("textarea")?.focus();
      const event = app.key("keydown", { key: "a", code: "KeyA", metaKey: mac, ctrlKey: !mac });
      expect(event.defaultPrevented).toBe(mac);
      expect(asked).toEqual(mac ? ["selectAll"] : []);
    }
  });

  it("takes the developer tools keys before the page", () => {
    const app = page(false);
    let pageSaw = 0;
    app.window.addEventListener("keydown", () => pageSaw++);
    app.key("keydown", { key: "F12" });
    app.key("keydown", { key: "I", ctrlKey: true, shiftKey: true });
    app.key("keydown", { key: "i", metaKey: true, altKey: true });
    app.key("keydown", { key: "i", ctrlKey: true, altKey: true, shiftKey: true });
    app.key("keydown", { key: "F12", shiftKey: true });
    app.key("keyup", { key: "F12" });
    expect(app.sent).toEqual([{ kind: "devtools" }, { kind: "devtools" }, { kind: "devtools" }]);
    expect(pageSaw).toBe(2);
  });

  it("steps the interface size with the key of the platform", () => {
    const mac = page(true);
    mac.key("keydown", { key: "=", metaKey: true });
    mac.key("keydown", { key: "+", metaKey: true, shiftKey: true });
    mac.key("keydown", { key: "-", metaKey: true });
    mac.key("keydown", { key: "0", metaKey: true });
    mac.key("keydown", { key: "=", ctrlKey: true });
    mac.key("keydown", { key: "=", metaKey: true, altKey: true });
    expect(mac.sent).toEqual([
      { kind: "interface-size", step: "larger" },
      { kind: "interface-size", step: "larger" },
      { kind: "interface-size", step: "smaller" },
      { kind: "interface-size", step: "default" },
    ]);
    const other = page(false);
    other.key("keydown", { key: "=", ctrlKey: true });
    other.key("keydown", { key: "=", metaKey: true });
    expect(other.sent).toEqual([{ kind: "interface-size", step: "larger" }]);
  });

  it("selects only the focused field or editable element", () => {
    const app = page(
      true,
      '<textarea id="field">hello world</textarea><div id="note" contenteditable="true">note <b>text</b></div><p>page</p>',
    );
    const field = app.document.getElementById("field") as HTMLTextAreaElement;
    field.focus();
    field.setSelectionRange(0, 0);
    expect(app.key("keydown", { key: "a", metaKey: true }).defaultPrevented).toBe(true);
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, 11]);
    const note = app.document.getElementById("note") as HTMLElement;
    note.focus();
    app.key("keydown", { key: "a", metaKey: true }, note);
    expect(app.window.getSelection()?.toString()).toBe("note text");
    note.blur();
    app.window.getSelection()?.removeAllRanges();
    expect(app.key("keydown", { key: "a", metaKey: true }).defaultPrevented).toBe(true);
    expect(app.window.getSelection()?.toString()).toBe("");
    expect(app.key("keydown", { key: "a", metaKey: true, shiftKey: true }).defaultPrevented).toBe(false);
    expect(app.sent).toEqual([]);
  });

  it("gives a canvas the select all key again", () => {
    const app = page(false, '<canvas id="terminal" tabindex="0"></canvas>');
    const canvas = app.document.getElementById("terminal") as HTMLCanvasElement;
    const seen: Array<{ key: string; ctrl: boolean; trusted: boolean }> = [];
    canvas.addEventListener("keydown", (event) =>
      seen.push({
        key: event.key,
        ctrl: event.ctrlKey,
        trusted: (event as unknown as { __trusted?: boolean }).__trusted === true,
      }),
    );
    canvas.focus();
    app.key("keydown", { key: "a", ctrlKey: true }, canvas);
    expect(seen).toEqual([{ key: "a", ctrl: true, trusted: false }]);
  });

  it("asks for the context menu of a link, an image and a selection", async () => {
    const app = page(true, '<a id="link" href="/docs"><img id="image" alt=""></a><p id="text">some text</p>');
    const event = app.rightClick(app.document.getElementById("link") as Element);
    expect(event.defaultPrevented).toBe(true);
    await app.settle();
    expect(app.sent).toHaveLength(1);
    const params = (app.sent[0] as { kind: string; params: Record<string, unknown> }).params;
    expect(app.sent[0].kind).toBe("context-menu");
    expect(params).toMatchObject({
      linkURL: "tauri://localhost/docs",
      isEditable: false,
      mediaType: "none",
      selectionText: "",
    });
    app.sent.length = 0;
    app.rightClick(app.document.getElementById("image") as Element);
    await app.settle();
    expect((app.sent[0] as { params: Record<string, unknown> }).params).toMatchObject({
      linkURL: "tauri://localhost/docs",
      mediaType: "image",
      hasImageContents: false,
    });
    app.sent.length = 0;
    const range = app.document.createRange();
    range.selectNodeContents(app.document.getElementById("text") as Element);
    app.window.getSelection()?.addRange(range);
    app.rightClick(app.document.getElementById("text") as Element);
    await app.settle();
    expect((app.sent[0] as { params: Record<string, unknown> }).params).toMatchObject({
      selectionText: "some text",
      linkURL: "",
    });
  });

  it("gives the edit state of a field", async () => {
    const app = page(
      true,
      '<input id="field" value="misspeled word"><input id="locked" readonly value="x"><textarea id="quiet" spellcheck="false">a</textarea>',
    );
    const field = app.document.getElementById("field") as HTMLInputElement;
    field.focus();
    field.setSelectionRange(0, 9);
    app.rightClick(field);
    await app.settle();
    expect((app.sent[0] as { params: Record<string, unknown> }).params).toMatchObject({
      selectionText: "misspeled",
      isEditable: true,
      spellcheck: true,
      editFlags: { canCut: true, canCopy: true, canPaste: true, canDelete: true, canSelectAll: true },
    });
    app.sent.length = 0;
    app.rightClick(app.document.getElementById("locked") as Element);
    app.rightClick(app.document.getElementById("quiet") as Element);
    await app.settle();
    expect((app.sent[0] as { params: Record<string, unknown> }).params).toMatchObject({ isEditable: false });
    expect((app.sent[1] as { params: Record<string, unknown> }).params).toMatchObject({
      isEditable: true,
      spellcheck: false,
    });
  });

  it("leaves the context menu to the page that cancels it", async () => {
    const app = page(false, '<div id="own"></div><div id="stopped"></div><div id="late"></div>');
    const own = app.document.getElementById("own") as Element;
    own.addEventListener("contextmenu", (event) => event.preventDefault());
    expect(app.rightClick(own).defaultPrevented).toBe(true);
    const stopped = app.document.getElementById("stopped") as Element;
    stopped.addEventListener("contextmenu", (event) => event.stopPropagation());
    expect(app.rightClick(stopped).defaultPrevented).toBe(true);
    const late = app.document.getElementById("late") as Element;
    late.addEventListener("contextmenu", (event) => {
      event.stopPropagation();
      event.preventDefault();
    });
    app.rightClick(late);
    await app.settle();
    expect(app.sent).toHaveLength(1);
    expect(app.sent[0].kind).toBe("context-menu");
  });

  it("opens the web view's own menu while shift is held", async () => {
    const app = page(true, "<p id='text'>x</p>");
    app.key("keydown", { key: "Shift", shiftKey: true });
    const event = app.rightClick(app.document.getElementById("text") as Element);
    expect(event.defaultPrevented).toBe(false);
    app.key("keyup", { key: "Shift" });
    app.rightClick(app.document.getElementById("text") as Element);
    app.key("keydown", { key: "Shift", shiftKey: true });
    app.window.dispatchEvent(new app.window.Event("blur"));
    app.rightClick(app.document.getElementById("text") as Element);
    await app.settle();
    expect(app.sent).toHaveLength(2);
  });

  it("ignores events that the page makes", async () => {
    const app = page(false, "<p id='text'>x</p>");
    app.document.dispatchEvent(
      new app.window.KeyboardEvent("keydown", { key: "F12", bubbles: true, cancelable: true }),
    );
    app.document
      .getElementById("text")
      ?.dispatchEvent(new app.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    await app.settle();
    expect(app.sent).toEqual([]);
  });

  it("copies the image of the menu and replaces a misspelled word", async () => {
    const app = page(true, '<img id="image" alt=""><input id="field" value="teh cat">');
    const scope = app.window as unknown as {
      __codebotCopyContextImage: () => Promise<void>;
      __codebotReplaceMisspelling: (word: string) => void;
    };
    await scope.__codebotCopyContextImage();
    expect(app.sent).toEqual([]);
    const image = app.document.getElementById("image") as HTMLImageElement;
    Object.defineProperty(image, "complete", { value: true });
    Object.defineProperty(image, "naturalWidth", { value: 2 });
    Object.defineProperty(image, "naturalHeight", { value: 1 });
    app.rightClick(image);
    await app.settle();
    app.sent.length = 0;
    await scope.__codebotCopyContextImage();
    expect(app.sent).toHaveLength(1);
    expect(app.sent[0].kind).toBe("context-image");
    const commands: unknown[][] = [];
    Object.assign(app.document, { execCommand: (...args: unknown[]) => commands.push(args) });
    scope.__codebotReplaceMisspelling("the");
    expect(commands).toEqual([["insertText", false, "the"]]);
  });

  it("asks for the terminal menu, with the terminal's own selection", async () => {
    const p = page(true, '<div class="terminal-host"><span>output</span></div>');
    const host = p.document.querySelector(".terminal-host") as HTMLElement;
    let selected = false;
    Object.assign(host, { codebotHasSelection: () => selected });
    const target = p.document.querySelector("span") as HTMLElement;
    p.rightClick(target);
    selected = true;
    await p.settle();
    expect(p.sent.at(-1)).toMatchObject({
      kind: "context-menu",
      params: { terminal: true, editFlags: { canCopy: true } },
    });
    selected = false;
    p.rightClick(target);
    await p.settle();
    expect(p.sent.at(-1)).toMatchObject({ params: { editFlags: { canCopy: false } } });
  });
});
