// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the terminal double holds only the members the code reads.
import type { Terminal } from "@xterm/xterm";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanSelection, clipboardKey, connectClipboard, quotedPaths } from "./terminal-clipboard";

function terminal(selection = "") {
  const textarea = document.createElement("textarea");
  const term = {
    textarea,
    selection,
    pasted: [] as string[],
    hasSelection: () => term.selection !== "",
    getSelection: () => term.selection,
    clearSelection: () => (term.selection = ""),
    selectAll: () => (term.selection = "all"),
    clear: () => undefined,
    focus: () => undefined,
    paste: (text: string) => term.pasted.push(text),
  };
  return term;
}

const key = (init: KeyboardEventInit) => new KeyboardEvent("keydown", { cancelable: true, ...init });
const written = vi.fn(async (_text: string) => undefined);

function fakeClipboard(): void {
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: written } });
}

afterEach(() => {
  written.mockClear();
  delete window.__codebotTerminalPaste;
  delete window.__codebotClipboardFiles;
});

async function pasted(platform: string, types: string[], text: string, files: string[]): Promise<string[]> {
  window.__codebotClipboardFiles = async () => files;
  const term = terminal();
  const host = document.createElement("div");
  const disconnect = connectClipboard(term as unknown as Terminal, host, platform);
  const event = new Event("paste", { cancelable: true });
  Object.defineProperty(event, "clipboardData", { value: { getData: () => text, types } });
  host.dispatchEvent(event);
  await new Promise((resolve) => setTimeout(resolve, 0));
  disconnect();
  return term.pasted;
}

describe("copy and paste keys", () => {
  it("copies with Ctrl+C only when text is selected", () => {
    fakeClipboard();
    const term = terminal("one   \ntwo ");
    const event = key({ key: "c", code: "KeyC", ctrlKey: true });
    expect(clipboardKey(term as unknown as Terminal, event, "win32")).toBe(false);
    expect(written).toHaveBeenCalledWith("one\ntwo");
    expect(term.selection).toBe("");
    const next = key({ key: "c", code: "KeyC", ctrlKey: true });
    expect(clipboardKey(term as unknown as Terminal, next, "win32")).toBe(true);
    expect(next.defaultPrevented).toBe(false);
  });

  it("keeps the selection with Ctrl+Shift+C", () => {
    fakeClipboard();
    const term = terminal("text");
    const event = key({ key: "C", code: "KeyC", ctrlKey: true, shiftKey: true });
    expect(clipboardKey(term as unknown as Terminal, event, "linux")).toBe(false);
    expect(term.selection).toBe("text");
  });

  it("leaves the paste to the web view on Windows and asks the shell on Linux", () => {
    const term = terminal() as unknown as Terminal;
    const paste = vi.fn();
    window.__codebotTerminalPaste = paste;
    for (const shiftKey of [false, true]) {
      const event = key({ key: "v", code: "KeyV", ctrlKey: true, shiftKey });
      expect(clipboardKey(term, event, "win32")).toBe(false);
      expect(event.defaultPrevented).toBe(false);
    }
    expect(clipboardKey(term, key({ key: "v", code: "KeyV", ctrlKey: true }), "linux")).toBe(true);
    expect(clipboardKey(term, key({ key: "V", code: "KeyV", ctrlKey: true, shiftKey: true }), "linux")).toBe(false);
    expect(paste).toHaveBeenCalledTimes(1);
  });

  it("does nothing on macOS, where the Edit menu has the keys", () => {
    const term = terminal("text") as unknown as Terminal;
    expect(clipboardKey(term, key({ key: "c", code: "KeyC", ctrlKey: true }), "darwin")).toBe(true);
  });
});

describe("copied and pasted text", () => {
  it("removes the spaces at the end of lines", () => {
    expect(cleanSelection("a  \r\n  b\t\nc ")).toBe("a\r\n  b\nc");
  });

  it("quotes paths for the shell", () => {
    expect(quotedPaths(["/tmp/a.txt", "/tmp/it's ü.png"], "darwin")).toBe("/tmp/a.txt '/tmp/it'\\''s ü.png' ");
    expect(quotedPaths(["C:\\a\\b.txt", "C:\\My Files\\c"], "win32")).toBe('C:\\a\\b.txt "C:\\My Files\\c" ');
  });

  it("never gives a Windows shell a path that could run", () => {
    expect(quotedPaths(["C:\\a,b", "C:\\$Recycle.Bin\\x", "C:\\$(calc).txt"], "win32")).toBe(
      '"C:\\a,b" "C:\\$Recycle.Bin\\x" \'C:\\$(calc).txt\' ',
    );
    expect(quotedPaths(["C:\\x” & calc.txt", "C:\\`a'b"], "win32")).toBe("");
  });

  it("quotes for fish as for bash, and leaves out a name with a control character", () => {
    expect(quotedPaths(["/tmp/a\\';id"], "linux")).toBe("'/tmp/a'\\\\''\\'';id' ");
    expect(quotedPaths(["/tmp/a\nid", "/tmp/b\u001b[201~"], "linux")).toBe("");
  });

  it("pastes the paths of copied files on Windows and Linux, and else the text", async () => {
    expect(await pasted("win32", ["Files"], "", ["C:\\My Files\\a.png"])).toEqual(['"C:\\My Files\\a.png" ']);
    expect(await pasted("linux", ["text/plain"], "/tmp/my file", ["/tmp/my file"])).toEqual(["'/tmp/my file' "]);
    expect(await pasted("linux", ["text/plain"], "/usr/bin/env -i", [])).toEqual(["/usr/bin/env -i"]);
    expect(await pasted("win32", ["text/plain", "Files"], "a\tb", [])).toEqual(["a\tb"]);
  });

  it("takes an escape out of a paste, so the text cannot end the bracketed paste", () => {
    const term = terminal();
    const host = document.createElement("div");
    const disconnect = connectClipboard(term as unknown as Terminal, host, "darwin");
    const event = new Event("paste", { cancelable: true });
    const data = { getData: () => "a\u001b[201~\nrm x\n", types: ["text/plain"] };
    Object.defineProperty(event, "clipboardData", { value: data });
    host.dispatchEvent(event);
    expect(term.pasted).toEqual(["a[201~\nrm x\n"]);
    expect(event.defaultPrevented).toBe(true);
    disconnect();
  });
});
