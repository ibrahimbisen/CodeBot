import type { ServerSummary, VoiceServerSettings } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { voiceServerComputers } from "./voice-server-computers";

function server(id: string, change: Partial<ServerSummary>, capabilities = ["voice-server-v1"]): ServerSummary {
  return {
    id,
    name: id,
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: false,
    logoUrl: null,
    role: "owner",
    active: false,
    compatibility: {
      localAppVersion: "1.0.0",
      hostAppVersion: "1.0.0",
      localProtocol: { minimum: 1, maximum: 12 },
      hostProtocol: { minimum: 1, maximum: 12 },
      negotiatedProtocol: 12,
      capabilities,
    },
    issue: null,
    ...change,
  };
}

const servers = [
  server("local", { kind: "local", compatibility: null }),
  server("owned", {}),
  server("managed", { role: "admin" }),
  server("shared", { role: "member" }),
  server("older", {}, []),
  server("self", { thisComputer: true }),
];

const saved: VoiceServerSettings = {
  address: "",
  hasApiKey: false,
  serverId: "older",
  routes: { dictation: false, speech: false, transcriptionModel: null, speechModel: null, voice: null },
};

describe("the computers that can lend their voice server", () => {
  it("offers only other computers that the person manages and that can do it", () => {
    expect(voiceServerComputers(servers, null).map(({ id }) => id)).toEqual(["owned", "managed"]);
  });

  it("keeps the saved computer in the list", () => {
    expect(voiceServerComputers(servers, saved).map(({ id }) => id)).toEqual(["owned", "managed", "older"]);
  });
});
