// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the tests give small fake dependencies to the real actions.
// Two sends in one tick (Enter and the send button) must make one message. A signal read inside an event handler
// shows the old value until the next flush, so the second call must not see the draft that the first one cleared.
import type { DraftAttachment } from "@codebot/contracts/ipc";
import { render, screen } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { EMPTY_DRAFT } from "../composer-draft";
import { threadDraftKey } from "../conversation-keys";
import type { ComposerDraft, ConversationProps } from "../conversation-types";
import { createComposerActions } from "./composer-actions";
import type { PendingSendStore } from "./pending-send-store";
import { createThreadComposerActions } from "./thread-composer-actions";

const picture: DraftAttachment = {
  id: "d1",
  name: "image.png",
  size: 3,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: null,
};

function setup() {
  const [drafts, setDrafts] = createSignal<Record<string, ComposerDraft>>({
    a1: { ...EMPTY_DRAFT, text: "hello", attachments: [picture] },
  });
  const add = vi.fn();
  const target = { agentId: "a1", serverId: "local" };
  const props = {
    agent: { id: "a1", provider: "codex" },
    agents: [],
    agentStatus: { providers: [] },
    modelOptions: [],
  };
  const deps = {
    props: props as unknown as ConversationProps,
    agentReady: () => true,
    attachmentBusy: () => false,
    uploadFailed: () => false,
    drafts,
    setDrafts,
    submitting: () => false,
    voicePhase: () => "idle",
    voiceThreadKey: () => undefined,
    currentTarget: () => target,
    currentDraft: () => drafts().a1 ?? EMPTY_DRAFT,
    currentEditingDeliveryId: () => null,
    editingDeliveryId: () => null,
    setComposerError: () => undefined,
    clearConversationError: () => undefined,
    followSentMessage: () => undefined,
    orderedQueuedDeliveries: () => [],
    typing: { idleTimer: undefined, agentId: null },
    stopComposerTyping: () => undefined,
    pendingSends: { add, list: () => [] } as unknown as PendingSendStore,
    promptComposerAnswer: () => undefined,
    clearSubmittedDraft: (_target: unknown, submitted: ComposerDraft) =>
      setDrafts((current) => {
        const draft = current.a1 ?? EMPTY_DRAFT;
        return {
          ...current,
          a1: {
            ...draft,
            text: draft.text === submitted.text ? "" : draft.text,
            attachments: draft.attachments.filter((item) => !submitted.attachments.some((sent) => sent.id === item.id)),
          },
        };
      }),
  };
  const actions = createComposerActions(deps as unknown as Parameters<typeof createComposerActions>[0]);
  return { actions, add };
}

describe("main chat composer", () => {
  it("sends once when it is submitted twice in one tick", () => {
    const { actions, add } = setup();
    render(() => (
      <button
        type="button"
        onClick={() => {
          actions.submitComposer();
          actions.submitComposer();
        }}
      >
        go
      </button>
    ));
    screen.getByRole("button").click();
    expect(add).toHaveBeenCalledTimes(1);
  });
});

describe("side thread composer", () => {
  it("sends once when it is submitted twice in one tick", async () => {
    const key = threadDraftKey({ agentId: "a1", serverId: "local" }, "t1");
    const [threadDrafts, setThreadDrafts] = createSignal<Record<string, ComposerDraft>>({
      [key]: { ...EMPTY_DRAFT, text: "hello", attachments: [picture] },
    });
    const props = {
      agent: { id: "a1", provider: "codex" },
      agents: [],
      agentStatus: { providers: [] },
      modelOptions: [],
      threads: { open: { id: "t1" }, acceptsReplies: false },
    };
    const actions = createThreadComposerActions({
      props: props as unknown as ConversationProps,
      threadDrafts,
      setThreadDrafts,
      pastePreviews: () => [],
      setPastePreviews: () => undefined,
    });
    const onSend = vi.fn(async (_text: string, _ids: string[], _reply?: string | null) => true);
    render(() => (
      <button
        type="button"
        onClick={() => {
          void actions.send({ onSend }, "hello", key);
          void actions.send({ onSend }, "hello", key);
        }}
      >
        go
      </button>
    ));
    screen.getByRole("button").click();
    await vi.waitFor(() => expect(onSend).toHaveBeenCalled());
    for (let turn = 0; turn < 10; turn += 1) await Promise.resolve();
    expect(onSend).toHaveBeenCalledTimes(1);
  });
});
