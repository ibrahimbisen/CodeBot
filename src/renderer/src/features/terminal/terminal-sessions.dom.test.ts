// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the page double holds only the terminal calls.
import type { CodeBotDesktopApi, TerminalData } from "@codebot/contracts/ipc";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { closeTerminalScope, mountTerminalPane, openTerminalTab, terminalScope } from "./terminal-sessions";

const SCOPE = "local\u0000project\u0000one";
const original = window.codebot;

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({ addListener: () => undefined, removeListener: () => undefined }));
});

afterEach(() => {
  closeTerminalScope(SCOPE);
  window.codebot = original;
  vi.unstubAllGlobals();
});

it("tells the terminal how much of its output the page has shown", async () => {
  let send: (event: TerminalData) => void = () => undefined;
  const shown = vi.fn(async (_input: { id: string; length: number }) => undefined);
  window.codebot = {
    ...original,
    terminal: {
      open: async () => ({ id: "one", shell: "zsh", cwd: "/" }),
      write: async () => undefined,
      shown,
      resize: async () => undefined,
      kill: async () => undefined,
      reset: async () => undefined,
      onData: (listener) => {
        send = listener;
        return () => undefined;
      },
      onExit: () => () => undefined,
    },
  } as CodeBotDesktopApi;
  openTerminalTab(SCOPE, null);
  const pane = await vi.waitUntil(() => terminalScope(SCOPE)?.activePane);
  const unmount = mountTerminalPane(pane, document.body);

  for (let line = 0; line < 300; line += 1) send({ id: "one", data: `${"é".repeat(999)}\n` });
  await vi.waitFor(() => expect(shown.mock.calls.length).toBeGreaterThanOrEqual(4));
  const lengths = shown.mock.calls.map(([input]) => input.length);
  expect(shown.mock.calls.every(([input]) => input.id === "one")).toBe(true);
  expect(lengths.every((length) => length >= 65_536 && length < 67_000)).toBe(true);
  expect(lengths.reduce((sum, length) => sum + length, 0)).toBeLessThanOrEqual(300_014);
  unmount();
});
