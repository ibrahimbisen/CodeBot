// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: a stub, only the props that these sections read exist.
import type { AgentAccessSnapshot, ServerGuests, TeamPresenceMember } from "@codebot/contracts/ipc";
import { cleanup, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ServerGuestsSection } from "./ServerGuestsSection";
import { createServerRolesSection } from "./ServerRolesSection";
import type { ServerSettingsSectionHost } from "./server-settings-section";

afterEach(() => cleanup());

const member = (id: string) => ({ id, name: id, role: "member" }) as unknown as TeamPresenceMember;

async function pass(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
  }
}

function sectionHost(
  props: Partial<ServerSettingsSectionHost["props"]>,
  members: () => TeamPresenceMember[],
): ServerSettingsSectionHost {
  return {
    props: Object.defineProperty({ open: true, server: { id: "local", kind: "local" }, ...props }, "members", {
      get: members,
    }) as unknown as ServerSettingsSectionHost["props"],
    local: () => true,
    configured: () => true,
    published: () => true,
    actionsAvailable: () => true,
    menuMount: () => undefined,
    busy: () => null,
    run: async (_key, action) => {
      await action();
      return true;
    },
    showCopyError: () => undefined,
  };
}

describe("after a member is removed", () => {
  it("the roles are read again", async () => {
    const [members, setMembers] = createSignal([member("ann"), member("bob")]);
    const getAgentAccess = vi.fn(
      async (): Promise<AgentAccessSnapshot> => ({ revision: 1, mine: {}, everyone: {}, roles: [] }),
    );
    const host = sectionHost(
      { agentAccess: { calls: { getAgentAccess, setAgentAccess: vi.fn() }, listAgents: async () => [] } },
      members,
    );
    render(() => {
      createServerRolesSection(host, () => true);
      return null;
    });
    await pass();
    expect(getAgentAccess).toHaveBeenCalledTimes(1);
    setMembers([member("ann"), { ...member("bob"), online: true }]);
    await pass();
    expect(getAgentAccess).toHaveBeenCalledTimes(1);
    setMembers([member("ann")]);
    await pass();
    expect(getAgentAccess).toHaveBeenCalledTimes(2);
  });

  it("a person who keeps the chats shows as a guest", async () => {
    const [members, setMembers] = createSignal([member("ann"), member("bob")]);
    let guests: ServerGuests = { guests: [] };
    const host = sectionHost({ serverGuests: { list: async () => guests, act: vi.fn() } }, members);
    render(() => <ServerGuestsSection host={host} />);
    await pass();
    expect(screen.queryByText("Bob Stone")).toBeNull();
    guests = {
      guests: [
        { memberId: "bob", name: "Bob Stone", email: "b@x.y", channelId: "c1", chatName: "Trip", memberInvited: false },
      ],
    };
    setMembers([member("ann")]);
    await pass();
    expect(screen.getByText("Bob Stone")).toBeInTheDocument();
  });
});
