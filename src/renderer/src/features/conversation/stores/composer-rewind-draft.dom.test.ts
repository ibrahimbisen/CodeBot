// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the tests give small fake dependencies to the real actions.
import type { AttachmentDataInput, DraftAttachment } from "@codebot/contracts/ipc";
import { afterEach, describe, expect, it, vi } from "vitest";
import { composerDraftKey } from "../conversation-keys";
import type { ComposerDraft, ConversationProps } from "../conversation-types";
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

const target = { agentId: "a1", serverId: "local" };
const key = composerDraftKey(target);

function setup(draft: ComposerDraft) {
  let drafts: Record<string, ComposerDraft> = { [key]: draft };
  const add = vi.fn();
  const setConversationError = vi.fn();
  const discardDraftAttachment = vi.fn();
  const importAttachmentData = vi.fn(async (data: AttachmentDataInput[]) =>
    data.map((item, index) => file(`new${index}`, item.name)),
  );
  const deps = {
    props: {
      agent: { id: "a1", provider: "claude" },
      runtime: { agent: { importAttachmentData, discardDraftAttachment } },
    } as unknown as ConversationProps,
    currentTarget: () => target,
    currentEditingDeliveryId: () => null,
    drafts: () => drafts,
    setDrafts: (change: (current: Record<string, ComposerDraft>) => Record<string, ComposerDraft>) => {
      drafts = change(drafts);
    },
    setComposerFocusRequest: vi.fn(),
    setConversationError,
    pendingSends: { add, list: () => [] } as unknown as PendingSendStore,
  };
  const actions = createComposerActions(deps as unknown as Parameters<typeof createComposerActions>[0]);
  return { actions, add, setConversationError, discardDraftAttachment, shown: () => drafts[key] };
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

const empty: ComposerDraft = { text: "", attachments: [], replyToMessageId: null };

afterEach(() => vi.unstubAllGlobals());

describe("the message box after going back", () => {
  it("gets the text and the files and sends nothing", async () => {
    serveFiles();
    const { actions, add, shown } = setup(empty);
    const draft = await actions.prepareRewindDraft({
      body: "read @[a.txt](attachment:old0)",
      attachments: [file("old0", "a.txt")],
      replyToMessageId: "m1",
    });
    expect(shown()?.text).toBe("");
    draft.apply();
    expect(shown()?.text).toBe("read @[a.txt](attachment:new0)");
    expect(shown()?.attachments.map((item) => item.id)).toEqual(["new0"]);
    expect(shown()?.replyToMessageId).toBe("m1");
    expect(add).not.toHaveBeenCalled();
  });

  it("keeps the draft that was there, and gives it back after an undo", async () => {
    serveFiles();
    const { actions, shown, discardDraftAttachment } = setup({
      ...empty,
      text: "my draft",
      attachments: [file("d1", "d.txt")],
    });
    const draft = await actions.prepareRewindDraft({ body: "earlier", attachments: [file("old0", "a.txt")] });
    draft.apply();
    expect(shown()?.text).toBe("earlier\n\nmy draft");
    expect(shown()?.attachments.map((item) => item.id)).toEqual(["new0", "d1"]);
    actions.takeBackRewindDraft();
    expect(shown()?.text).toBe("my draft");
    expect(shown()?.attachments.map((item) => item.id)).toEqual(["d1"]);
    expect(discardDraftAttachment.mock.calls.map(([id]) => id)).toEqual(["new0"]);
  });

  it("does not take back a text that the user changed", async () => {
    const { actions, shown } = setup(empty);
    (await actions.prepareRewindDraft({ body: "earlier" })).apply();
    const changed = shown();
    if (changed) changed.text = "earlier, but better";
    actions.takeBackRewindDraft();
    expect(shown()?.text).toBe("earlier, but better");
  });

  it("names a file that is gone and keeps the rest", async () => {
    serveFiles(["old1"]);
    const { actions, shown, setConversationError } = setup(empty);
    const attachments = [file("old0", "a.txt"), file("old1", "b.txt")];
    (await actions.prepareRewindDraft({ body: "read", attachments })).apply();
    expect(shown()?.attachments.map((item) => item.name)).toEqual(["a.txt"]);
    expect(setConversationError.mock.calls[0]?.[1]).toContain("b.txt");
  });
});
