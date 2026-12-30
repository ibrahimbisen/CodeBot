import { describe, expect, it } from "vitest";
import { isTailscalePath } from "./team-webrtc-private-network";

describe("the Tailscale path", () => {
  it.each([
    ["100.64.0.1", "100.127.255.254", true],
    [null, "100.100.1.2", true],
    ["a1b2.local", "100.100.1.2", true],
    ["fd7a:115c:a1e0::1", "fd7a:115c:a1e0:ab12::2", true],
    ["192.168.1.5", "192.168.1.6", false],
    ["100.100.1.2", "203.0.113.9", false],
    ["100.128.0.1", "100.63.0.1", false],
    ["fd00::1", "fd00::2", false],
    [null, null, false],
  ])("%s to %s is %s", (local, remote, expected) => {
    expect(isTailscalePath({ address: local }, { address: remote })).toBe(expected);
  });
});
