import { generateKeyPairSync } from "node:crypto";
import {
  createInviteUrl,
  inviteUrlForQrCode,
  parseInviteUrl,
  parsePastedInvite,
} from "@codebot/contracts/invite-links";
import { remoteHostFingerprint } from "@codebot/team-client/host-key-handover";
import { RemoteTeamDirectoryClient } from "@codebot/team-client/remote-directory";
import { Effect } from "effect";
import { describe, expect, it } from "vitest";

const SERVICE = "https://account.example.test";
const options = { selfHostedApiOrigin: SERVICE };
const publicKey = generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "pem" }).toString();
const payload = {
  apiUrl: `${SERVICE}/`,
  serverId: "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b",
  fingerprint: remoteHostFingerprint(publicKey),
  token: "ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210abcd",
};
const link = createInviteUrl(payload, options);

describe("invitation links", () => {
  it("open the join page of the account service and are read again", () => {
    expect(link).toMatch(/^https:\/\/account\.example\.test\/join#server=/u);
    expect(parseInviteUrl(link, options)).toEqual(payload);
    const bad = [
      link.replace("account.example.test", "evil.example.test"),
      link.replace("https:", "http:"),
      link.replace("/join#", "/other#"),
      link.replace("https://", "https://user@"),
      `${link}&api=https%3A%2F%2Fevil.example.test%2F`,
      `${link}&invite=${payload.token}`,
    ];
    for (const value of bad) expect(() => parseInviteUrl(value, options), value).toThrow();
    expect(() => parseInviteUrl(link, {})).toThrow();
  });

  it("keep the form for older phone apps in the QR code", () => {
    const code = inviteUrlForQrCode(link);
    expect(code).toMatch(/^codebot:\/\/join\?api=/u);
    expect(parseInviteUrl(code, options)).toEqual(payload);
    expect(inviteUrlForQrCode("codebot://join?invite=x")).toBe("codebot://join?invite=x");
  });

  it("are found in pasted text", () => {
    for (const value of [link, inviteUrlForQrCode(link)]) {
      const pasted = [
        ` ${value}\n`,
        `<${value}>`,
        `“${value}”`,
        `(${value}).`,
        `${value}, thanks`,
        `See https://example.com first. Join: ${value}\nBye`,
        value.replaceAll("&", "&amp;"),
      ];
      for (const text of pasted) expect(parsePastedInvite(text, options), text).toEqual(payload);
    }
    expect(() => parsePastedInvite("hello", options)).toThrow("Enter a valid CodeBot invitation link.");
    const evil = link.replace("account.example.test", "evil.example.test");
    expect(() => parsePastedInvite(`<${evil}>`, options)).toThrow("The CodeBot invitation link is invalid.");
  });

  it("let a member with another role join again", async () => {
    const preview = {
      hostId: payload.serverId,
      hostName: "Studio",
      role: "admin",
      expiresAt: Date.now() + 60_000,
      emailBound: false,
      permanent: false,
      devicePublicKey: publicKey,
      keyHandovers: [],
      chatName: "Design",
      fromName: "Robin",
    };
    const accepted = { hostId: payload.serverId, membershipId: "m-1", role: "member" };
    const directory = new RemoteTeamDirectoryClient({
      apiUrl: SERVICE,
      token: "session",
      inviteLinks: options,
      verifyHostKeySignature: () => Effect.succeed(false),
      fetch: async (input) => Response.json(String(input).endsWith("/preview") ? preview : accepted),
    });
    expect(await Effect.runPromise(directory.previewInvite(link))).toMatchObject({
      chatName: "Design",
      fromName: "Robin",
    });
    const host = await Effect.runPromise(directory.acceptInvite(link));
    expect(host).toMatchObject({ hostId: payload.serverId, role: "member" });
  });
});
