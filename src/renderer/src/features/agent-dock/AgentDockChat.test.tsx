// A picture pasted into the dock chat goes to the file code of the app, shows as a thumbnail above the text line with a
// remove button, and lets the send button work without text.
import type { DraftAttachment } from "@codebot/contracts/ipc";
import { AgentDockChat } from "@codebot/ui/features/agent-dock/AgentDockChat";
import { render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";

const picture: DraftAttachment = {
  id: "d1",
  name: "image.png",
  size: 3,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: "data:image/png;base64,AAAA",
};

function mount(rowFiles: DraftAttachment[]) {
  const onPasteFiles = vi.fn(async (_files: File[]) => undefined);
  const onRemoveFile = vi.fn();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  render(() => (
    <AgentDockChat
      seat={{
        kind: "agent",
        agent: {
          id: "a1",
          name: "Ada",
          title: "",
          description: "",
          avatarSeed: "a1",
          avatarHue: null,
          avatarUrl: null,
        },
        mood: "idle",
        state: undefined,
        temporary: false,
      }}
      chat={{ messages: [], working: false, wait: null }}
      draft=""
      pending={[]}
      error={null}
      sending={false}
      focusRequest={0}
      onDraftChange={() => undefined}
      onSend={() => undefined}
      onClose={() => undefined}
      onRemove={() => undefined}
      onAdd={() => undefined}
      onOpenInMain={() => undefined}
      onOpenTakeover={() => undefined}
      agents={[]}
      files={rowFiles}
      rowFiles={rowFiles}
      onPasteFiles={onPasteFiles}
      onRemoveFile={onRemoveFile}
    />
  ));
  return { onPasteFiles, onRemoveFile };
}

describe("dock chat pasted pictures", () => {
  it("hands a pasted image file to the file code", () => {
    const { onPasteFiles } = mount([]);
    const editor = screen.getByRole("textbox");
    const file = new File([new Uint8Array([1, 2, 3])], "image.png", { type: "image/png" });
    const event = Object.assign(new Event("paste", { bubbles: true, cancelable: true }), {
      clipboardData: { files: [file], items: [], getData: () => "" },
    });
    editor.dispatchEvent(event);
    flush();
    expect(onPasteFiles).toHaveBeenCalledOnce();
    expect(onPasteFiles.mock.calls[0]?.[0]).toEqual([file]);
  });

  it("shows the thumbnail above the text with a remove button, and the send button works without text", () => {
    const { onRemoveFile } = mount([picture]);
    flush();
    expect(screen.getAllByRole("button", { name: /image\.png/i })).toHaveLength(2);
    const remove = screen.getByRole("button", { name: /remove.*image\.png/i });
    remove.click();
    const send = document.querySelector<HTMLButtonElement>("button[type=submit]");
    expect(send?.disabled).toBe(false);
    expect(onRemoveFile).toHaveBeenCalledWith(picture);
  });
});
