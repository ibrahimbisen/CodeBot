// The unsent text of a direct chat is still there after a restart of the app.
import { createRoot, createSignal, flush } from "solid-js";
import { beforeEach, describe, expect, it } from "vitest";
import { readStoredComposerDrafts, writeComposerDraftsOnChange } from "./composer-draft-storage";

async function settle() {
  flush();
  await new Promise((resolve) => setTimeout(resolve, 0));
  flush();
}

describe("the draft of a direct chat", () => {
  beforeEach(() => window.localStorage.clear());

  it("is stored for each person and goes away when the box is empty", async () => {
    const [directDrafts, setDirectDrafts] = createSignal<Record<string, string>>({});
    const dispose = createRoot((disposeRoot) => {
      writeComposerDraftsOnChange({
        drafts: () => ({}),
        channelDrafts: () => ({}),
        threadDrafts: () => ({}),
        editingAgentId: () => null,
        editingServerId: () => null,
        editingDraftBackup: () => null,
        threadQueueEdit: () => null,
        unsentTexts: () => ({}),
        directDrafts,
      });
      return disposeRoot;
    });
    await settle();
    setDirectDrafts({ ann: "see you at", bob: "  " });
    await settle();
    dispose();
    expect(readStoredComposerDrafts().direct).toEqual({ ann: "see you at" });
  });
});
