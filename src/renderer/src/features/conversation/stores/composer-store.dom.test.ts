// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the test gives small fake dependencies to the real store.
import { createRoot, createSignal, flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { EMPTY_DRAFT } from "../composer-draft";
import { composerDraftKey } from "../conversation-keys";
import type { ComposerDraft, ConversationProps } from "../conversation-types";
import { type ComposerStoreDeps, createComposerStore } from "./composer-store";

const ada = { agentId: "ada", serverId: "local" };
const bob = { agentId: "bob", serverId: "local" };

describe("the text of a command that failed", () => {
  it("goes back to its own chat and keeps what the user typed there", () => {
    const [drafts, setDrafts] = createSignal<Record<string, ComposerDraft>>({
      [composerDraftKey(bob)]: { ...EMPTY_DRAFT, text: "for Bob" },
    });
    const store = createRoot(() =>
      createComposerStore({
        props: { agent: { id: "bob" }, server: { id: "local" } } as unknown as ConversationProps,
        drafts,
        setDrafts,
        conversationErrors: () => ({}),
        setConversationErrors: () => undefined,
        composerErrors: () => ({}),
        setComposerErrors: () => undefined,
        editingAgentId: () => null,
        editingServerId: () => null,
        editingDeliveryId: () => null,
        editingPendingSave: () => null,
        pastePreviews: () => [],
        seenMessageIds: new Set(),
      } satisfies ComposerStoreDeps),
    );
    store.restoreDraftText(ada, "/goal ship it");
    flush();
    expect(drafts()[composerDraftKey(ada)]?.text).toBe("/goal ship it");
    expect(drafts()[composerDraftKey(bob)]?.text).toBe("for Bob");
    store.restoreDraftText(bob, "/goal rest");
    flush();
    expect(drafts()[composerDraftKey(bob)]?.text).toBe("/goal rest\nfor Bob");
  });
});
