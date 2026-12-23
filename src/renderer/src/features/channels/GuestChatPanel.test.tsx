import type { ChannelPage, ChatGuestView, ServerSummary } from "@codebot/contracts/ipc";
import type { VisitingAgents } from "@codebot/contracts/visiting-agents";
import { cleanup, fireEvent, render, screen, within } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { lookProfile } from "./agent-look-profile";
import { GuestChatSettingsPane } from "./GuestChatPanel";
import { VisitingAgentDialog } from "./VisitingAgents";

const state = vi.hoisted((): { channels: unknown } => ({ channels: null }));
const leave = vi.hoisted(() => vi.fn());
vi.mock("./channels-context", () => ({ useChannels: () => state.channels }));
vi.mock("../servers/servers-context", () => ({ useServers: () => ({ setServerMuted: vi.fn() }) }));
vi.mock("../servers/server-settings", () => ({ useServerSettings: () => ({ requestLeaveServer: leave }) }));

const PICTURE = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'/%3E";

function channels(visiting: VisitingAgents) {
  state.channels = {
    people: () => [],
    selfMemberId: () => "me",
    visiting: {
      supported: () => true,
      tooOld: () => false,
      loaded: () => true,
      of: () => visiting,
      load: vi.fn(async () => undefined),
      act: vi.fn(async () => ({ ok: true })),
      ownAgents: async () => [
        {
          id: "atlas",
          name: "Atlas",
          canVisit: true,
          look: { avatarSeed: "atlas", avatarHue: 30, avatarUrl: PICTURE },
        },
      ],
      profile: (_channel: string, id: string) => lookProfile(id, id),
    },
  };
}

const page: ChannelPage = {
  channel: {
    id: "c1",
    name: "Trip",
    title: "",
    instructions: "",
    members: [{ agentId: "max" }],
    leadAgentId: "max",
    archived: false,
    revision: 1,
    createdAt: "2026-01-01T00:00:00.000Z",
    people: [
      { memberId: "ada", since: "start" },
      { memberId: "me", since: "start" },
    ],
  },
  messages: [],
  tasks: [],
  olderCursor: null,
  throughSequence: 0,
};

const server: ServerSummary = {
  id: "host",
  name: "Chat: Trip",
  kind: "remote",
  state: "online",
  apiUrl: null,
  logoUrl: null,
  remoteDesktopAvailable: false,
  role: "member",
  active: true,
  notificationsMuted: false,
  notificationsMutedUntil: null,
  notificationLevel: "all",
};

const [others] = createSignal([{ memberId: "ada", name: "Ada" }]);
const [people] = createSignal([...others(), { memberId: "me", name: "You" }]);

function panel(view: Partial<ChatGuestView>, bringAgent: (() => void) | undefined) {
  const guestView: ChatGuestView = {
    channelId: "c1",
    memberId: "me",
    chatName: "Trip",
    hostName: "Ada",
    mayAskAgents: true,
    agents: [{ id: "max", name: "Max" }],
    ...view,
  };
  render(() => (
    <GuestChatSettingsPane
      channelId="c1"
      maxWidth={() => 800}
      onWidthChange={() => undefined}
      onClose={() => undefined}
      chat={{
        view: () => guestView,
        page: () => page,
        group: {
          isGroup: () => true,
          people,
          others,
          nameOf: (memberId) => memberId,
          typingNames: () => [],
          offline: () => false,
          hasAgents: () => true,
        },
        hostName: () => "Ada",
        host: () => ({ memberId: "ada", name: "Ada" }),
        server: () => server,
        agents: () => [lookProfile("max", "Max")],
        bringAgent: () => bringAgent,
      }}
    />
  ));
}

afterEach(cleanup);

const ownerControls = ["Add people", "Add agent", "Rules for all agents", "Memories", "Routines", "Agents answer"];

describe("the group chat panel of an invited person", () => {
  it("shows the people, the agents and what this person may do, and no setting of the owner", () => {
    channels({ mayBring: true, canTrust: false, trusted: [], agents: [] });
    const bring = vi.fn();
    panel({}, bring);
    expect(screen.getByText("Owner")).toBeTruthy();
    expect(screen.getByText("Max")).toBeTruthy();
    expect(screen.getByText("2 people, 1 agent")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Bring my agent" }));
    expect(bring).toHaveBeenCalledOnce();
    for (const label of ownerControls) expect(screen.queryByText(label)).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Leave chat" }));
    expect(leave).toHaveBeenCalledWith("host", expect.anything());
    expect(screen.queryByText(/Ada can let/)).toBeNull();
  });

  it("says that the owner can turn it on, with no dead button", () => {
    channels({ mayBring: false, canTrust: false, trusted: [], agents: [] });
    panel({ mayAskAgents: false, agents: [] }, undefined);
    expect(screen.queryByRole("button", { name: "Bring my agent" })).toBeNull();
    expect(screen.getByText("Ada can let invited people ask the agents.")).toBeTruthy();
    expect(screen.getByText("Ada can let you bring your own agents.")).toBeTruthy();
  });

  it("shows the own picture of an agent in the list of agents to bring", async () => {
    channels({ mayBring: true, canTrust: false, trusted: [], agents: [] });
    render(() => <VisitingAgentDialog channelId="c1" onClose={() => undefined} />);
    const trigger = await vi.waitFor(() => screen.getByRole("button", { name: /Which agent|Choose/i }));
    fireEvent.pointerDown(trigger, { button: 0, pointerType: "mouse" });
    const option = await vi.waitFor(() => screen.getByRole("option", { hidden: true }));
    expect(option.textContent).toContain("Atlas");
    expect(within(option).getByRole("presentation", { hidden: true }).getAttribute("src")).toBe(PICTURE);
  });
});
