// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the page double holds only the calls of this test.
import type { ServerSummary } from "@codebot/contracts/ipc";
import { flush } from "solid-js";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { usesRemoteDevServers, usesRemoteTerminals } from "./remote-tools-access";

const original = window.codebot;
const listTerminals = vi.fn(async (_serverId: string) => ({ terminals: [] }));

function server(id: string, change: Partial<ServerSummary> = {}): ServerSummary {
  return {
    id,
    name: id,
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: false,
    logoUrl: null,
    role: "owner",
    active: true,
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    compatibility: {
      localAppVersion: "1.0.0",
      hostAppVersion: "1.0.0",
      protocol: 10,
      capabilities: ["remote-terminals-v1", "remote-dev-servers-v1"],
    },
    ...change,
  } as ServerSummary;
}

const oldHost = {
  compatibility: { ...server("x").compatibility, capabilities: ["browser-view"] },
} as Partial<ServerSummary>;

beforeEach(() => {
  listTerminals.mockReset().mockResolvedValue({ terminals: [] });
  window.codebot = { ...original, remoteTools: { ...original?.remoteTools, listTerminals } } as typeof window.codebot;
});

afterEach(() => {
  window.codebot = original;
});

it("shows the tools of another server only when that server supports them", () => {
  expect(usesRemoteTerminals(server("new"))).toBe(true);
  expect(usesRemoteDevServers(server("new"))).toBe(true);
  expect(usesRemoteTerminals(server("old", oldHost))).toBe(false);
  expect(usesRemoteDevServers(server("old", oldHost))).toBe(false);
  expect(usesRemoteTerminals(server("unknown", { compatibility: null }))).toBe(false);
  expect(usesRemoteTerminals(server("local", { kind: "local" }))).toBe(false);
  expect(usesRemoteTerminals(undefined)).toBe(false);
  expect(listTerminals).not.toHaveBeenCalled();
});

it("asks the host once if a member may use its terminals", async () => {
  const member = server("team", { role: "member" });
  expect(usesRemoteTerminals(member)).toBe(false);
  expect(usesRemoteTerminals(member)).toBe(false);
  await vi.waitFor(() => {
    flush();
    expect(usesRemoteTerminals(member)).toBe(true);
  });
  expect(listTerminals.mock.calls).toEqual([["team"]]);
});

it("keeps the tools hidden when the host refuses", async () => {
  listTerminals.mockRejectedValue(new Error("Only the owner can use terminals."));
  const admin = server("closed", { role: "admin" });
  expect(usesRemoteTerminals(admin)).toBe(false);
  await vi.waitFor(() => expect(listTerminals).toHaveBeenCalledTimes(1));
  await Promise.resolve();
  flush();
  expect(usesRemoteTerminals(admin)).toBe(false);
});
