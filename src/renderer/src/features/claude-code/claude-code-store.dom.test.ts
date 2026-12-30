// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: a stub, only the calls that the store makes exist.
import type { ClaudeHook, ClaudeSettingsOverview, CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { flush } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { createClaudeCodeStore } from "./claude-code-store";

const hook = {
  scope: "user",
  event: "Stop",
  matcher: "",
  command: "say done",
  timeout: null,
  groupIndex: 0,
  hookIndex: 1,
} as unknown as ClaudeHook;
const calls: string[] = [];
const saveHook = vi.fn<(input: unknown) => Promise<void>>();
const removeHook = vi.fn<(input: unknown) => Promise<void>>();

function edit(store: ReturnType<typeof createClaudeCodeStore>): void {
  store.setHookDraft({
    original: hook,
    scope: "user",
    event: "Stop",
    matcher: "",
    command: "say done",
    timeout: "",
  });
  flush();
  store.patchHookDraft({ scope: "local" });
  flush();
}

beforeEach(() => {
  calls.length = 0;
  saveHook.mockReset();
  removeHook.mockReset();
  saveHook.mockImplementation(async () => void calls.push("save"));
  removeHook.mockImplementation(async () => void calls.push("remove"));
  vi.stubGlobal("codebot", {
    claudeSettings: { get: async () => ({}) as ClaudeSettingsOverview, saveHook, removeHook },
  } as unknown as CodeBotDesktopApi);
});

describe("a hook that moves to another settings file", () => {
  it("is stored before the old one is removed", async () => {
    const store = createClaudeCodeStore();
    edit(store);
    await store.saveHook();
    flush();
    expect(calls).toEqual(["save", "remove"]);
    expect(removeHook.mock.calls[0]?.[0]).toMatchObject({ scope: "user", hookIndex: 1, expectedCommand: "say done" });
    expect(store.state.hookDraft).toBeNull();
  });

  it("stays, with the form open, when it cannot be stored", async () => {
    saveHook.mockRejectedValueOnce(new Error("The file is not valid JSON."));
    const store = createClaudeCodeStore();
    edit(store);
    await store.saveHook();
    flush();
    expect(removeHook).not.toHaveBeenCalled();
    expect(store.state.hookDraft?.command).toBe("say done");
  });
});

describe("a form that is not saved", () => {
  it("is still there when the page comes back, one time", () => {
    const store = createClaudeCodeStore();
    edit(store);
    expect(store.hookDirty()).toBe(true);
    store.keepDrafts();
    const again = createClaudeCodeStore();
    expect(again.state.hookDraft?.scope).toBe("local");
    expect(again.hookDirty()).toBe(true);
    expect(createClaudeCodeStore().state.hookDraft).toBeNull();
  });
});
