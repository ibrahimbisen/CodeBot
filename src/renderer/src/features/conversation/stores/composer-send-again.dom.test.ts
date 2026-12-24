// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the tests give small fake dependencies to the real actions.
import type { AttachmentDataInput, DraftAttachment } from "@codebot/contracts/ipc";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConversationProps } from "../conversation-types";
import { createComposerActions } from "./composer-actions";
import type { PendingSendStore } from "./pending-send-store";

function file(id: string, name: string): DraftAttachment {
  return {
    id,
    name,
    size: 3,
    kind: "file",
    mimeType: "text/plain",
    previewKind: "text",
    previewUrl: `codebot-attachment://file/${id}`,
  };
}

function setup(importFails = false) {
  const add = vi.fn();
  const setConversationError = vi.fn();
  const importAttachmentData = vi.fn(async (data: AttachmentDataInput[]) => {
    if (importFails) throw new Error("The disk is full.");
    return data.map((item, index) => file(`new${index}`, item.name));
  });
  const target = { agentId: "a1", serverId: "local" };
  const deps = {
    props: {
      agent: { id: "a1", provider: "claude" },
      agents: [],
      agentStatus: { providers: [] },
      modelOptions: [],
      runtime: { agent: { importAttachmentData, discardDraftAttachment: vi.fn() } },
    } as unknown as ConversationProps,
    agentReady: () => true,
    submitting: () => false,
    currentTarget: () => target,
    followSentMessage: () => undefined,
    orderedQueuedDeliveries: () => [],
    setConversationError,
    pendingSends: { add, list: () => [] } as unknown as PendingSendStore,
  };
  const actions = createComposerActions(deps as unknown as Parameters<typeof createComposerActions>[0]);
  return { actions, add, importAttachmentData, setConversationError };
}

function serveFiles(gone: string[] = []) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => ({
      ok: !gone.some((id) => url.endsWith(id)),
      blob: async () => new Blob([`bytes of ${url}`]),
    })),
  );
}

afterEach(() => vi.unstubAllGlobals());

describe("send a message again", () => {
  it("sends the text, the reply and new copies of all files", async () => {
    serveFiles();
    const { actions, add, importAttachmentData } = setup();
    const body = "read @[a.txt](attachment:old0)";
    const attachments = [file("old0", "a.txt"), file("old1", "b.txt")];
    expect(await actions.sendMessageAgain({ body, attachments, replyToMessageId: "m1" })).toBe(true);
    const imported = importAttachmentData.mock.calls[0]?.[0] ?? [];
    expect(imported.map((item) => [item.name, new TextDecoder().decode(item.bytes)])).toEqual([
      ["a.txt", "bytes of codebot-attachment://file/old0"],
      ["b.txt", "bytes of codebot-attachment://file/old1"],
    ]);
    const sent = add.mock.calls[0]?.[1];
    expect(sent.text).toBe("read @[a.txt](attachment:new0)");
    expect(sent.draft.attachments.map((item: DraftAttachment) => item.id)).toEqual(["new0", "new1"]);
    expect(sent.draft.replyToMessageId).toBe("m1");
  });

  it("sends a message that has only a file", async () => {
    serveFiles();
    const { actions, add } = setup();
    expect(await actions.sendMessageAgain({ body: "", attachments: [file("old0", "a.txt")] })).toBe(true);
    expect(add.mock.calls[0]?.[1].draft.attachments).toHaveLength(1);
  });

  it("sends nothing and names the file when a file is gone", async () => {
    serveFiles(["old1"]);
    const { actions, add, importAttachmentData, setConversationError } = setup();
    const attachments = [file("old0", "a.txt"), file("old1", "b.txt")];
    expect(await actions.sendMessageAgain({ body: "read", attachments })).toBe(false);
    expect(add).not.toHaveBeenCalled();
    expect(importAttachmentData).not.toHaveBeenCalled();
    const text = setConversationError.mock.calls[0]?.[1];
    expect(text).toContain("no longer available: b.txt.");
    expect(text).not.toContain("a.txt");
  });

  it("sends nothing when the files cannot be copied", async () => {
    serveFiles();
    const { actions, add, setConversationError } = setup(true);
    expect(await actions.sendMessageAgain({ body: "read", attachments: [file("old0", "a.txt")] })).toBe(false);
    expect(add).not.toHaveBeenCalled();
    expect(setConversationError).toHaveBeenCalledOnce();
  });

  it("sends a message without files as before", async () => {
    const { actions, add, importAttachmentData } = setup();
    expect(await actions.sendMessageAgain({ body: "hello" })).toBe(true);
    expect(importAttachmentData).not.toHaveBeenCalled();
    expect(add.mock.calls[0]?.[1]).toMatchObject({ text: "hello", draft: { attachments: [] } });
  });
});
