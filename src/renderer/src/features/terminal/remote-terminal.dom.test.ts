// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the page double holds only the terminal calls.
import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { flush } from "solid-js";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  closeTerminalScope,
  mountTerminalPane,
  openTerminalTab,
  terminalPane,
  terminalScope,
} from "./terminal-sessions";

const SCOPE = "studio\u0000project\u0000one";
const original = window.codebot;
const local = { open: vi.fn(), write: vi.fn() };
const typed: { sequence: number; data: string; serverId: string }[] = [];
const closed: string[] = [];
let broken = false;
let failedReads = 0;
let exitCode: number | null = null;

const remoteTools = {
  listTerminals: async () => ({ terminals: [{ id: "left", shell: "zsh", cwd: "/", startedAt: 1, running: true }] }),
  openTerminal: vi.fn(async (_input: { cwd: string | null }, _serverId: string) => ({
    id: "one",
    shell: "fish",
    cwd: "/shop",
    startedAt: 2,
    running: true,
  })),
  readTerminal: async ({ after }: { after: number }) => {
    await new Promise((resolve) => setTimeout(resolve, 2));
    if (broken) {
      failedReads += 1;
      throw new Error("The connection is lost.");
    }
    const text = "ready";
    return {
      data: text.slice(after),
      from: after,
      next: text.length,
      inputSequence: typed.length,
      running: exitCode === null,
      exitCode,
    };
  },
  writeTerminal: async ({ sequence, data }: { sequence: number; data: string }, serverId: string) => {
    typed.push({ sequence, data, serverId });
    return { sequence };
  },
  resizeTerminal: async () => undefined,
  closeTerminal: async ({ id }: { id: string }) => {
    closed.push(id);
  },
};

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({ addListener: () => undefined, removeListener: () => undefined }));
  window.codebot = { ...original, terminal: local, remoteTools } as unknown as CodeBotDesktopApi;
});

afterEach(() => {
  closeTerminalScope(SCOPE);
  window.codebot = original;
  vi.unstubAllGlobals();
});

it("runs the terminal of another server there and not on this computer", async () => {
  openTerminalTab(SCOPE, "/shop", "make dev\r");
  const pane = await vi.waitUntil(() => terminalScope(SCOPE)?.activePane);
  const unmount = mountTerminalPane(pane, document.body);
  await vi.waitFor(() => {
    flush();
    expect(terminalPane(pane)).toMatchObject({ status: "running", shell: "fish" });
  });
  expect(remoteTools.openTerminal.mock.calls[0]).toMatchObject([{ cwd: "/shop" }, "studio"]);
  await vi.waitFor(() => expect(typed).toEqual([{ sequence: 1, data: "make dev\r", serverId: "studio" }]));
  expect(closed).toEqual(["left"]);

  broken = true;
  await vi.waitFor(() => expect(failedReads).toBeGreaterThan(0));
  await vi.waitFor(() => {
    flush();
    expect(terminalPane(pane)).toMatchObject({ status: "running", lost: true });
  });
  broken = false;
  exitCode = 0;
  await vi.waitFor(
    () => {
      flush();
      expect(terminalPane(pane)).toMatchObject({ status: "exited", lost: false });
    },
    { timeout: 4_000 },
  );
  expect(typed).toHaveLength(1);
  expect(local.open).not.toHaveBeenCalled();
  expect(local.write).not.toHaveBeenCalled();
  unmount();
});
