import { decodeVisitingAgents } from "@codebot/contracts/visiting-agents";
import { describe, expect, it } from "vitest";

const agent = (avatarUrl: string) => ({
  agentId: "visiting:0b9c",
  name: "Nova",
  ownerMemberId: "ann",
  ownerName: "Ann",
  state: "ready",
  waiting: 0,
  avatarSeed: "nova:1",
  avatarHue: null,
  avatarUrl,
});

const picture = (avatarUrl: string) => decodeVisitingAgents({ agents: [agent(avatarUrl)] }).agents[0]?.look?.avatarUrl;

describe("the picture of a visiting agent", () => {
  it("is taken only as the picture that the computer of the chat keeps for it", () => {
    const local = "codebot-avatar://agent/visiting%3A0b9c?v=1&type=image%2Fpng";
    const remote = "codebot-remote-avatar://host-1/visiting%3A0b9c?v=1&type=image%2Fpng";
    expect(picture(local)).toBe(local);
    expect(picture(remote)).toBe(remote);
    expect(picture("https://tracker.example/pixel.png")).toBeUndefined();
    expect(picture("codebot-avatar://agent/chief?v=1")).toBeUndefined();
    expect(picture("data:image/png;base64,AAAA")).toBeUndefined();
  });
});
