// The message box of a direct chat keeps the keyboard while a message is sent.
import type { DirectMessage, TeamPresenceMember } from "@codebot/contracts/ipc";
import { DirectConversation } from "@codebot/ui/features/conversation/DirectConversation";
import { cleanup, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.stubGlobal("matchMedia", (query: string) => ({
  matches: true,
  media: query,
  addEventListener: () => undefined,
  removeEventListener: () => undefined,
}));
vi.stubGlobal(
  "ResizeObserver",
  class {
    observe() {}
    unobserve() {}
    disconnect() {}
  },
);

const member: TeamPresenceMember = {
  id: "m-ann",
  name: "Ann",
  email: "ann@example.com",
  role: "member",
  online: true,
  typingAgentId: null,
  username: "ann",
  createdAt: "2026-08-19T00:00:00.000Z",
  disabled: false,
};

describe("the message box of a direct chat", () => {
  afterEach(cleanup);

  it("keeps the keyboard when the Send button is pressed", () => {
    const onSend = vi.fn(() => new Promise<never>(() => undefined));
    render(() => (
      <DirectConversation
        member={member}
        currentMemberId="m-self"
        snapshot={undefined}
        loading={false}
        loadError={null}
        typing={false}
        onSend={onSend}
        onMarkRead={async () => undefined}
        onTypingChange={() => undefined}
      />
    ));
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Ann" });
    input.value = "hello";
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    flush();
    const send = screen.getByRole("button", { name: "Send direct message" });
    send.focus();
    send.click();
    flush();

    expect(onSend).toHaveBeenCalledOnce();
    expect(input).toHaveFocus();
    // A disabled field loses the keyboard in WebKit.
    expect(input).not.toBeDisabled();
    expect(input).toHaveAttribute("readonly");
  });
});

describe("the draft of a direct chat on screen", () => {
  afterEach(cleanup);

  it("is in the box when the chat opens again, and a send that ends after the chat was left empties it", async () => {
    const [text, setText] = createSignal("see you at");
    const [sending, setSending] = createSignal(false);
    const draft = { text, setText, sending, setSending };
    let deliver: () => void = () => undefined;
    const onSend = vi.fn(
      () =>
        new Promise<{ message: DirectMessage }>((resolve) => {
          deliver = () =>
            resolve({
              message: {
                id: "1",
                threadId: "t",
                senderMemberId: "m-self",
                recipientMemberId: "m-ann",
                text: "see you at",
                createdAt: "2026-08-19T00:00:00.000Z",
                sequence: 1,
              },
            });
        }),
    );
    const open = () =>
      render(() => (
        <DirectConversation
          draft={draft}
          member={member}
          currentMemberId="m-self"
          snapshot={undefined}
          loading={false}
          loadError={null}
          typing={false}
          onSend={onSend}
          onMarkRead={async () => undefined}
          onTypingChange={() => undefined}
        />
      ));
    open();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Ann" }).value).toBe("see you at");
    screen.getByRole("button", { name: "Send direct message" }).click();
    flush();
    cleanup();
    open();
    // The message is still on its way: it cannot be sent a second time.
    expect(screen.getByRole("button", { name: "Send direct message" })).toBeDisabled();
    deliver();
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Ann" }).value).toBe("");
    expect(onSend).toHaveBeenCalledOnce();
  });
});
