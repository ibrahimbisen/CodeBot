// A side chat shows the same server label as the main chat, and it opens to the text of the message.
import type { AgentProfile } from "@codebot/ui/data";
import { AgentThreadView } from "@codebot/ui/features/conversation/threads/AgentThreadView";
import { render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { expect, it, vi } from "vitest";

// biome-ignore lint/nursery/noUnsafeTypeAssertion: the test gives only the fields that are read.
const agent = { id: "chief", name: "Chief", title: "", avatarSeed: "chief", avatarHue: null } as AgentProfile;

it("labels a message of another server in a side chat", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  render(() => (
    <AgentThreadView
      task={null}
      limit={1}
      agent={agent}
      agents={[agent]}
      messages={[
        {
          id: "m1",
          author: "agent",
          body: "The render is done.",
          time: "",
          kind: "action-marker",
          actionMarker: {
            kind: "agent-message",
            direction: "incoming",
            sourceAgentId: "nova@h-studio",
            targetDeliveries: [{ agentId: "chief", status: "completed" }],
            status: "completed",
            timestamp: "2026-01-02T09:00:00.000Z",
            messageId: "m1",
            replyToMessageId: null,
            expectsReply: true,
            peers: [{ id: "nova@h-studio", name: "Nova", server: "Studio PC" }],
          },
          exchange: {
            direction: "incoming",
            messageId: "m1",
            senderAgentId: "nova@h-studio",
            recipientAgentIds: ["chief"],
            replyToMessageId: null,
            deliveries: [],
          },
        },
      ]}
      draft=""
      onDraftChange={() => undefined}
      onSelectAgent={() => undefined}
      onSend={async () => true}
      onStop={() => undefined}
      onOpenLink={() => undefined}
      onPreview={() => undefined}
      onAttachmentAction={() => undefined}
      onRespondApproval={async () => true}
    />
  ));
  flush();
  const label = screen.getByRole("group", { name: "From Nova · Studio PC" });
  label.querySelector("button")?.click();
  flush();
  expect(label.textContent).toContain("The render is done.");
});
