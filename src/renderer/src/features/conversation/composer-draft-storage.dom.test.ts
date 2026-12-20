import { createRoot, flush } from "solid-js";
import { beforeEach, describe, expect, it } from "vitest";
import { readStoredComposerDrafts, writeComposerDraftsOnChange } from "./composer-draft-storage";
import { createPendingSendStore, pendingSendRetrySafe } from "./stores/pending-send-store";

async function settle() {
  for (let index = 0; index < 5; index += 1) {
    flush();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

describe("a message that was not sent", () => {
  beforeEach(() => window.localStorage.clear());

  it("is in the message box of its chat when the app opens again", async () => {
    const target = { agentId: "trip", serverId: "host-1" };
    let store!: ReturnType<typeof createPendingSendStore>;
    const dispose = createRoot((disposeRoot) => {
      store = createPendingSendStore();
      writeComposerDraftsOnChange({
        drafts: () => ({}),
        channelDrafts: () => ({}),
        threadDrafts: () => ({}),
        editingAgentId: () => null,
        editingServerId: () => null,
        editingDraftBackup: () => null,
        threadQueueEdit: () => null,
        unsentTexts: store.unsentTexts,
        unsentChannelTexts: store.unsentChannelTexts,
      });
      return disposeRoot;
    });
    await settle();
    store.add(
      target,
      {
        draft: { text: "written while the host is off", attachments: [], replyToMessageId: null },
        text: "written while the host is off",
        retrySafe: true,
        channel: true,
      },
      async () => ({ error: "The chat is not connected now." }),
    );
    await settle();
    const failed = store.list(target)[0];
    expect(failed?.state).toBe("failed");
    expect(failed && pendingSendRetrySafe(failed)).toBe(true);
    dispose();
    const stored = readStoredComposerDrafts();
    expect(stored.channels["host-1:trip"]?.text).toBe("written while the host is off");
    expect(stored.agents["host-1:trip"]).toBeUndefined();
  });
});
