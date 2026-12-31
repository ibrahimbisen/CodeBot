// The dock chat sends a message with a pasted picture once, empties the field after a good send, and keeps text and
// pictures after a failed send. It uses the real dock component and its store.
import type { DraftAttachment } from "@codebot/contracts/ipc";
import {
  AgentDock,
  type AgentDockDrafts,
  type AgentDockFiles,
  type AgentDockSeat,
  type AgentDockSendResult,
  createAgentDockDrafts,
} from "@codebot/ui/features/agent-dock/AgentDock";
import { cleanup, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const picture = (id: string): DraftAttachment => ({
  id,
  name: "image.png",
  size: 3,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: "data:image/png;base64,AAAA",
});
const agent = { id: "a1", name: "Ada", title: "", description: "", avatarSeed: "a1", avatarHue: null, avatarUrl: null };
const tick = async () => {
  await new Promise((resolve) => setTimeout(resolve, 0));
  flush();
};

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
});
afterEach(() => cleanup());

async function mount(options: {
  onSend: (text: string, ids: string[]) => Promise<AgentDockSendResult>;
  paste?: AgentDockFiles["paste"];
  drafts?: AgentDockDrafts;
}) {
  const files: AgentDockFiles = {
    paste: options.paste ?? (async () => ({ result: undefined, accepted: [picture("d1")] })),
    discard: () => {},
  };
  render(() => (
    <AgentDock
      seats={[{ kind: "agent", agent, mood: "idle", state: undefined, temporary: false } satisfies AgentDockSeat]}
      available={[]}
      availableChannels={[]}
      chat={() => ({ messages: [], working: false, wait: null })}
      onAdd={() => {}}
      onRemove={() => {}}
      onSend={(_seat, text, ids) => options.onSend(text, ids)}
      files={files}
      drafts={options.drafts}
      onOpenInMain={() => {}}
      agents={[]}
    />
  ));
  flush();
  screen.getByRole("button", { name: /Chat with Ada/ }).click();
  await tick();
  await tick();
  const editor = await screen.findByRole("textbox", {}, { timeout: 20_000 });
  return {
    editor,
    send: () => {
      const button = document.querySelector<HTMLButtonElement>("button[type=submit]");
      if (!button) throw new Error("no send button");
      return button;
    },
    thumbnails: () => document.querySelectorAll(".composer-attachment-row img, .composer-attachment img").length,
    pastePicture() {
      const file = new File([new Uint8Array([1])], "image.png", { type: "image/png" });
      editor.dispatchEvent(
        Object.assign(new Event("paste", { bubbles: true, cancelable: true }), {
          clipboardData: { files: [file], items: [], getData: () => "" },
        }),
      );
    },
    removeButtons: () => screen.queryAllByRole("button", { name: /remove.*image\.png/i }).length,
    enter: () => editor.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })),
  };
}

async function typeText(editor: HTMLElement, text: string) {
  editor.textContent = text;
  editor.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
  await tick();
}

describe("dock chat send with a pasted picture", () => {
  it("sends once when the send button is pressed twice in one tick, and the field is empty after", async () => {
    const onSend = vi
      .fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>()
      .mockResolvedValue({ messageId: "m1" });
    const dock = await mount({ onSend });
    dock.pastePicture();
    await tick();
    await tick();
    expect(dock.removeButtons()).toBe(1);
    await typeText(dock.editor, "hello");
    dock.send().click();
    dock.send().click();
    await tick();
    await tick();
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend.mock.calls[0]?.[1]).toEqual(["d1"]);
    expect(dock.removeButtons()).toBe(0);
    expect(dock.editor.textContent).toBe("");
  });

  it("sends once when Enter and the button come in one tick", async () => {
    const onSend = vi
      .fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>()
      .mockResolvedValue({ messageId: "m1" });
    const dock = await mount({ onSend });
    dock.pastePicture();
    await tick();
    await tick();
    await typeText(dock.editor, "hello");
    dock.enter();
    dock.send().click();
    await tick();
    await tick();
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(dock.removeButtons()).toBe(0);
  });

  it("does not send while the picture is still being prepared, then sends it once", async () => {
    let release: (() => void) | undefined;
    const onSend = vi
      .fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>()
      .mockResolvedValue({ messageId: "m1" });
    const dock = await mount({
      onSend,
      paste: () =>
        new Promise((resolve) => {
          release = () => resolve({ result: undefined, accepted: [picture("d1")] });
        }),
    });
    await typeText(dock.editor, "hello");
    dock.pastePicture();
    await tick();
    dock.send().click();
    await tick();
    expect(onSend).not.toHaveBeenCalled();
    release?.();
    await tick();
    await tick();
    dock.send().click();
    await tick();
    await tick();
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend.mock.calls[0]?.[1]).toEqual(["d1"]);
    expect(dock.removeButtons()).toBe(0);
  });

  it("keeps text and picture after a failed send, and sends them again with the same picture", async () => {
    const onSend = vi
      .fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>()
      .mockResolvedValueOnce({ error: "Network down" })
      .mockResolvedValueOnce({ messageId: "m2" });
    const dock = await mount({ onSend });
    dock.pastePicture();
    await tick();
    await tick();
    await typeText(dock.editor, "hello");
    dock.send().click();
    await tick();
    await tick();
    expect(dock.removeButtons()).toBe(1);
    expect(dock.editor.textContent).toBe("hello");
    expect(screen.getByText("Network down")).toBeTruthy();
    dock.send().click();
    await tick();
    await tick();
    expect(onSend).toHaveBeenCalledTimes(2);
    expect(onSend.mock.calls[1]?.[1]).toEqual(["d1"]);
    expect(dock.removeButtons()).toBe(0);
    expect(dock.editor.textContent).toBe("");
  });

  it("drops a picture that the host says is gone, keeps the text, and shows no id", async () => {
    const onSend = vi
      .fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>()
      .mockResolvedValueOnce({ error: "Attachment draft no longer exists: d1" })
      .mockResolvedValueOnce({ messageId: "m2" });
    const dock = await mount({ onSend });
    dock.pastePicture();
    await tick();
    await tick();
    await typeText(dock.editor, "hello");
    dock.send().click();
    await tick();
    await tick();
    expect(dock.removeButtons()).toBe(0);
    expect(dock.editor.textContent).toBe("hello");
    expect(document.body.textContent).not.toContain("d1");
    expect(document.body.textContent).toContain("Paste the picture again");
    dock.send().click();
    await tick();
    await tick();
    expect(onSend.mock.calls[1]?.[1]).toEqual([]);
  });
  it("keeps the text that the user typed while a send runs, after the text of the failed message", async () => {
    let fail: (() => void) | undefined;
    const onSend = vi.fn(
      () =>
        new Promise<AgentDockSendResult>((resolve) => {
          fail = () => resolve({ error: "Network down" });
        }),
    );
    const dock = await mount({ onSend });
    await typeText(dock.editor, "first");
    dock.send().click();
    await tick();
    await typeText(dock.editor, "second");
    fail?.();
    await tick();
    await tick();
    expect(dock.editor.textContent).toContain("first");
    expect(dock.editor.textContent).toContain("second");
  });

  it("does not send a picture again that an earlier send used, when a late paste brings it back", async () => {
    const onSend = vi.fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>().mockResolvedValue({
      messageId: "m1",
    });
    const dock = await mount({ onSend });
    dock.pastePicture();
    await tick();
    await tick();
    await typeText(dock.editor, "one");
    dock.send().click();
    await tick();
    await tick();
    dock.pastePicture();
    await tick();
    await tick();
    await typeText(dock.editor, "two");
    dock.send().click();
    await tick();
    await tick();
    expect(onSend).toHaveBeenCalledTimes(2);
    expect(onSend.mock.calls[1]?.[1]).toEqual([]);
    expect(dock.removeButtons()).toBe(0);
  });
});

describe("dock chat text", () => {
  it("is still there when the dock comes back", async () => {
    const drafts = createAgentDockDrafts();
    const onSend = vi.fn<(text: string, ids: string[]) => Promise<AgentDockSendResult>>();
    const dock = await mount({ onSend, drafts });
    await typeText(dock.editor, "half a message");
    cleanup();
    const again = await mount({ onSend, drafts });
    expect(again.editor.textContent).toBe("half a message");
  });
});
