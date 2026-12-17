import type { ServerSummary } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { serverSupportsCapability } from "./server-capabilities";

const joined = (capabilities: string[]): ServerSummary => ({
  id: "joined",
  name: "joined",
  kind: "remote",
  state: "online",
  active: true,
  role: "member",
  apiUrl: null,
  logoUrl: null,
  remoteDesktopAvailable: false,
  notificationsMuted: false,
  notificationsMutedUntil: null,
  notificationLevel: "all",
  compatibility: {
    localAppVersion: "1.2.3",
    hostAppVersion: "1.2.3",
    localProtocol: { minimum: 1, maximum: 10 },
    hostProtocol: { minimum: 1, maximum: 10 },
    negotiatedProtocol: 10,
    capabilities,
  },
});

describe("sidebar folders of a joined server", () => {
  it("can change when the server names only the folder routes", () => {
    expect(serverSupportsCapability(joined(["sidebar-folders-v1"]), "sidebar-layout")).toBe(true);
  });

  it("can change on an older server that names only the released layout routes", () => {
    const older = joined(["sidebar-layout"]);
    expect(serverSupportsCapability(older, "sidebar-layout")).toBe(true);
    expect(serverSupportsCapability(older, "sidebar-folders-v1")).toBe(false);
  });

  it("stay closed on a server that has neither", () => {
    expect(serverSupportsCapability(joined(["agent-duplication"]), "sidebar-layout")).toBe(false);
  });
});
