import type { SentChatInvitation } from "@codebot/contracts/chat-invitations";
import { describe, expect, it } from "vitest";
import { accountServiceLacksPath, knownMemberLimit, memberContact, shownAppInvitations } from "./server-members-view";

function invitation(email: string, state: SentChatInvitation["state"]): SentChatInvitation {
  return {
    kind: "server",
    role: "member",
    inviteId: `invite-${email}`,
    email,
    userId: null,
    name: null,
    state,
    stateAt: 1,
    createdAt: 1,
    expiresAt: 2,
    delivery: "app",
  };
}

describe("the members page", () => {
  it("shows no member limit until the server gives one", () => {
    expect(knownMemberLimit({}, true)).toBeNull();
    expect(knownMemberLimit({ memberLimit: 1000 }, true)).toBe(1000);
    expect(knownMemberLimit({ memberLimit: 1000 }, false)).toBeNull();
  });

  it("does not show an accepted invitation of a person who is not a member now", () => {
    const list = [
      invitation("ann@example.com", "joined"),
      invitation("Bob@example.com", "joined"),
      invitation("cy@example.com", "sent"),
    ];
    const shown = shownAppInvitations(list, new Set(["bob@example.com"]));
    expect(shown.map((entry) => entry.email)).toEqual(["Bob@example.com", "cy@example.com"]);
  });

  it("shows no second line for a person whose email the server does not give", () => {
    expect(memberContact({ email: null, username: "Ann Member", name: "Ann Member" })).toBeNull();
    expect(memberContact({ email: "ann@example.com", username: "ann@example.com", name: "Ann Member" })).toBe(
      "ann@example.com",
    );
    expect(memberContact({ email: null, username: "ann", name: "Ann Member" })).toBe("ann");
  });

  it("knows an account service that has no such function", () => {
    const missing = Object.assign(new Error("Error[ref:http/404/not_found]: The account service has no such path."), {
      reference: "http/404/not_found",
    });
    expect(accountServiceLacksPath(missing)).toBe(true);
    expect(accountServiceLacksPath(new Error("The account service did not answer in time. Try again."))).toBe(false);
  });
});
