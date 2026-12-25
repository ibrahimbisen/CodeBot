// The message box of a direct chat keeps the keyboard while a message is sent.
import type { TeamPresenceMember } from "@codebot/contracts/ipc";
import { DirectConversation } from "@codebot/ui/features/conversation/DirectConversation";
import { cleanup, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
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
