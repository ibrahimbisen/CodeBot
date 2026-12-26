// The shared decoder of the web app and the phone keeps the names of the agents and servers of an exchange.

import { describe, expect, it } from "vitest";
import { projectProviderAwareConversation } from "../../../../../packages/contracts/src/team-protocol/provider-aware-codec";

function projected(peers: unknown) {
  const exchange = { direction: "incoming", messageId: "m1", senderBotId: "nova@h-studio", deliveries: [], peers };
  return projectProviderAwareConversation({ messages: [{ id: "m1", exchange }] }, false);
}

describe("peers of an exchange on the wire", () => {
  it("keeps id, name and server", () => {
    const peer = { id: "nova@h-studio", name: "Nova", server: "Studio PC" };
    expect(projected([{ ...peer, other: "dropped" }])).toMatchObject({ messages: [{ exchange: { peers: [peer] } }] });
  });

  it("stays optional and leaves a bad entry out", () => {
    expect(JSON.stringify(projected(undefined))).not.toContain("peers");
    expect(JSON.stringify(projected("no list"))).not.toContain("peers");
    expect(projected([{ id: 3 }])).toMatchObject({ messages: [{ exchange: { peers: [] } }] });
  });
});
