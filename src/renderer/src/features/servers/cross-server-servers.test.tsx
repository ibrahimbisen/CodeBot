// The label of a message with an agent on another server: it takes the server from the real server list, it still
// reads well for a server that is offline, removed or unknown, it says when a sent message waits or failed, and in a
// chat of another computer it names this computer.
import type { AgentDockPresentation, HostStatus, ServerSummary } from "@codebot/contracts/ipc";
import { isAgentDockPresentation } from "@codebot/contracts/ipc";
import type { AgentMessage, AgentMessageMarkerModel } from "@codebot/ui/data";
import { isDockRow } from "@codebot/ui/features/agent-dock/AgentDockChat";
import {
  CrossServerMessage,
  CrossServerProvider,
  crossServerDelivery,
  crossServerDirectory,
  isCrossServerMarker,
} from "@codebot/ui/features/conversation/cross-server";
import { render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { dockMessage } from "../agent-dock/agent-dock-messages";
import { peerServers } from "./cross-server-servers";

const HOST = {
  serverId: "h-mac",
  serverName: "Kitchen Mac",
  logoUrl: null,
  appearance: null,
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the test gives only the fields that are read.
} as HostStatus;

function server(id: string, name: string, state: ServerSummary["state"]): ServerSummary {
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the test gives only the fields that are read.
  return { id, name, state, kind: "remote", logoUrl: null } as ServerSummary;
}

const SERVERS = [
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the test gives only the fields that are read.
  { id: "local", name: "Local", kind: "local", state: "online", logoUrl: null } as ServerSummary,
  server("h-studio", "Studio PC", "online"),
  server("h-office", "Office Mac", "offline"),
];

function marker(
  direction: "incoming" | "outgoing",
  other: string,
  options: { name?: string; status?: AgentMessageMarkerModel["targetDeliveries"][number]["status"] } = {},
): AgentMessageMarkerModel {
  const serverId = other.split("@")[1];
  return {
    kind: "agent-message",
    direction,
    sourceAgentId: direction === "incoming" ? other : "chief",
    targetDeliveries: [{ agentId: direction === "incoming" ? "chief" : other, status: options.status ?? "completed" }],
    status: "completed",
    timestamp: "2026-01-02T09:00:00.000Z",
    messageId: "m1",
    replyToMessageId: null,
    expectsReply: true,
    ...(serverId ? { peers: [{ id: other, name: options.name ?? "Nova", server: "Old name" }] } : {}),
  };
}

function label(shown: AgentMessageMarkerModel, chatIsHere = true): string {
  const directory = crossServerDirectory(peerServers(SERVERS, HOST), chatIsHere);
  const view = render(() => (
    <CrossServerProvider directory={directory}>
      <CrossServerMessage marker={shown} agents={[{ id: "chief", name: "Chief" }]} />
    </CrossServerProvider>
  ));
  const text = screen.getByRole("group").getAttribute("aria-label") ?? "";
  view.unmount();
  return text;
}

describe("messages between servers", () => {
  it("takes only messages with an agent on another server", () => {
    expect(isCrossServerMarker(marker("incoming", "research"))).toBe(false);
    expect(isCrossServerMarker(marker("outgoing", "research"))).toBe(false);
    expect(isCrossServerMarker(marker("incoming", "nova@h-studio"))).toBe(true);
    expect(isCrossServerMarker(marker("outgoing", "nova@h-studio"))).toBe(true);
  });

  it("uses the name of the server list and says offline", () => {
    expect(label(marker("incoming", "nova@h-studio"))).toBe("From Nova · Studio PC");
    expect(label(marker("outgoing", "nova@h-office"))).toBe("To Nova · Office Mac, offline");
  });

  it("names this computer in a chat of another computer", () => {
    expect(label(marker("outgoing", "nova@h-mac"), false)).toBe("To Nova · Kitchen Mac");
  });

  it("reads well for a removed and an unknown server, without an id", () => {
    expect(label(marker("incoming", "nova@h-gone"))).toBe("From Nova · Old name, removed");
    expect(label(marker("incoming", "nova@h-gone"), false)).toBe("From Nova · Old name");
    const bare = { ...marker("incoming", "nova@h-gone"), peers: [] };
    expect(label(bare, false)).toBe("From Unavailable agent · Another server");
  });

  it("says when a sent message waits, failed or was stopped", () => {
    expect(label(marker("outgoing", "nova@h-studio", { status: "queued" }))).toBe("To Nova · Studio PC, Waiting");
    expect(label(marker("outgoing", "nova@h-studio", { status: "failed" }))).toBe("To Nova · Studio PC, Not delivered");
    expect(label(marker("outgoing", "nova@h-studio", { status: "cancelled" }))).toBe("To Nova · Studio PC, Stopped");
    expect(crossServerDelivery(marker("incoming", "nova@h-studio", { status: "queued" }))).toBeUndefined();
  });

  it("opens and closes the text", () => {
    render(() => (
      <CrossServerMessage
        marker={marker("incoming", "nova@h-studio")}
        agents={[]}
        text={(_, frame) => frame(<p>Hi</p>)}
      />
    ));
    const button = screen.getByRole("button");
    expect(button.getAttribute("aria-expanded")).toBe("false");
    button.click();
    flush();
    expect(button.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("Hi")).toBeTruthy();
  });

  it("goes to the floating chat with its server ends", () => {
    const message: AgentMessage = {
      id: "m1",
      author: "agent",
      body: "Hi",
      time: "",
      kind: "action-marker",
      actionMarker: marker("outgoing", "nova@h-studio", { status: "queued" }),
    };
    expect(isDockRow(message)).toBe(true);
    expect(isDockRow({ ...message, actionMarker: marker("outgoing", "research") })).toBe(false);
    const sent = dockMessage(message);
    expect(sent.exchange?.peers).toEqual([{ id: "nova@h-studio", name: "Nova", server: "Old name" }]);
    const presentation: AgentDockPresentation = {
      serverId: "local",
      display: { kind: "primary" },
      edge: "right",
      autoHide: false,
      edgeStrip: false,
      sizePercent: 100,
      offsets: [],
      seats: [],
      available: [],
      availableChannels: [],
      agents: [],
      chats: [
        {
          seat: { kind: "agent", id: "chief" },
          messages: [sent],
          working: false,
          wait: null,
          approval: null,
          prompt: null,
          takeover: null,
          usageLimit: null,
        },
      ],
      results: [],
      peerServers: peerServers(SERVERS, HOST),
    };
    expect(isAgentDockPresentation(presentation)).toBe(true);
  });
});
