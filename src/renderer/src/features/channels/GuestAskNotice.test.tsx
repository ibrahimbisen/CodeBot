import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GuestAskNotice } from "./GuestAskNotice";

const state = vi.hoisted((): { current: unknown } => ({ current: null }));
vi.mock("./channels-context", () => ({ useChannels: () => state.current }));

function channels(access: { mayAskAgents: boolean; canSetAgents: boolean }, guests: number) {
  const setAgents = vi.fn(async () => ({ ok: true as const }));
  const load = vi.fn(async () => ({ ok: true as const }));
  state.current = {
    groupChatSupported: () => true,
    state: {
      page: {
        channel: {
          id: "c1",
          archived: false,
          members: [{ agentId: "planner" }],
          people: [{ memberId: "owner" }, { memberId: "guest" }],
        },
      },
    },
    invites: {
      supported: () => true,
      load,
      setAgents,
      access: () => ({ ...access, canManage: true }),
      guests: () => Array.from({ length: guests }, () => ({ memberId: "guest" })),
      list: () => [],
    },
  };
  return { setAgents, load };
}

const notice = () => screen.queryByText("Invited people cannot see or ask the agents in this chat.");

afterEach(cleanup);

describe("the notice that invited people cannot ask the agents", () => {
  it("shows to the owner and allows it only after a confirmation", async () => {
    const chat = channels({ mayAskAgents: false, canSetAgents: true }, 1);
    render(() => <GuestAskNotice channelId="c1" />);
    await Promise.resolve();
    expect(chat.load).toHaveBeenCalledWith("c1");
    fireEvent.click(screen.getByRole("button", { name: "Let them ask" }));
    expect(chat.setAgents).not.toHaveBeenCalled();
    await screen.findByText("Let invited people ask the agents?");
    const buttons = screen.getAllByRole("button", { name: "Let them ask", hidden: true });
    const confirm = buttons.at(-1);
    if (!confirm) throw new Error("no confirm button");
    fireEvent.click(confirm);
    await vi.waitFor(() => expect(chat.setAgents).toHaveBeenCalledWith("c1", true));
  });

  it.each([
    ["the permission is on", { mayAskAgents: true, canSetAgents: true }, 1],
    ["the reader is not the owner", { mayAskAgents: false, canSetAgents: false }, 1],
    ["no person is invited", { mayAskAgents: false, canSetAgents: true }, 0],
  ])("does not show when %s", (_name, access, guests) => {
    channels(access, guests);
    render(() => <GuestAskNotice channelId="c1" />);
    expect(notice()).toBeNull();
  });
});
