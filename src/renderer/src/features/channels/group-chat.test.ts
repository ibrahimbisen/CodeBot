import type { ChannelPerson } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  canCreateGroupChat,
  groupChatDraft,
  groupChatName,
  mentionedMemberIds,
  peopleAfterAdd,
  peopleAfterRemove,
  sinceMessageTime,
  typingNames,
} from "./group-chat";

const alice = { memberId: "m-alice", name: "Alice Chen" };
const maya = { memberId: "m-maya", name: "Maya Singh" };

describe("group chat name", () => {
  it("uses the typed name, else the names that were picked", () => {
    expect(groupChatName("  Trip ", ["Alice"])).toBe("Trip");
    expect(groupChatName("", ["Alice Chen", "Maya Singh"])).toBe("Alice Chen, Maya Singh");
  });

  it("keeps the name inside 80 characters", () => {
    const name = groupChatName("", ["x".repeat(60), "y".repeat(60)]);
    expect(Array.from(name)).toHaveLength(80);
    expect(name.endsWith("…")).toBe(true);
  });
});

describe("group chat draft", () => {
  it("needs one person or one agent", () => {
    expect(canCreateGroupChat({ people: 0, agents: 0 })).toBe(false);
    expect(canCreateGroupChat({ people: 1, agents: 0 })).toBe(true);
    expect(canCreateGroupChat({ people: 0, agents: 1 })).toBe(true);
  });

  it("makes a people chat with one other person; the host adds the creator", () => {
    const draft = groupChatDraft({
      name: "",
      selfMemberId: "m-self",
      people: [alice],
      agentIds: [],
      agentNames: [],
    });
    expect(draft).toMatchObject({
      name: "Alice Chen",
      members: [],
      leadAgentId: null,
      talk: "people",
      people: [{ memberId: "m-alice", since: "start" }],
    });
  });

  it("makes an agents-only channel without people fields", () => {
    const draft = groupChatDraft({
      name: "Room",
      selfMemberId: "m-self",
      people: [],
      agentIds: ["a", "a", "b"],
      agentNames: ["A", "B"],
    });
    expect(draft.members).toEqual([{ agentId: "a" }, { agentId: "b" }]);
    expect(draft.leadAgentId).toBe("a");
    expect(draft.people).toBeUndefined();
    expect(draft.talk).toBeUndefined();
  });
});

describe("mentions", () => {
  it("finds the people named with @, whole names only", () => {
    expect(mentionedMemberIds("Thanks @Maya Singh, see you", [alice, maya])).toEqual(["m-maya"]);
    expect(mentionedMemberIds("mail@Alice Chen.example", [alice])).toEqual([]);
    expect(mentionedMemberIds("@Alice Chenny", [alice])).toEqual([]);
    expect(mentionedMemberIds("@alice  chen and @Maya Singh", [alice, maya])).toEqual(["m-alice", "m-maya"]);
  });

  it("calls only the person with the longer name when one name starts the other", () => {
    const people = [
      { memberId: "m-ann", name: "Ann" },
      { memberId: "m-ann-lee", name: "Ann Lee" },
    ];
    expect(mentionedMemberIds("@Ann Lee, look", people)).toEqual(["m-ann-lee"]);
    expect(mentionedMemberIds("@Ann Lee and @Ann", people)).toEqual(["m-ann", "m-ann-lee"]);
  });
});

describe("typing", () => {
  it("lists the others whose typing has not ended", () => {
    const names = typingNames({ "m-alice": 2_000, "m-maya": 500, "m-self": 2_000 }, 1_000, "m-self", (id) =>
      id === "m-alice" ? "Alice" : id === "m-maya" ? "Maya" : "Me",
    );
    expect(names).toEqual(["Alice"]);
  });
});

describe("people changes", () => {
  const current: ChannelPerson[] = [
    { memberId: "m-self", since: "start" },
    { memberId: "m-alice", since: 7 },
  ];

  it("adds a person without a position, so the host gives the next one", () => {
    expect(peopleAfterAdd(current, ["m-maya", "m-alice"], false)).toEqual([...current, { memberId: "m-maya" }]);
  });

  it("asks for the earlier messages with since start", () => {
    expect(peopleAfterAdd(current, ["m-maya"], true).at(-1)).toEqual({ memberId: "m-maya", since: "start" });
  });

  it("removes one person and keeps the rest", () => {
    expect(peopleAfterRemove(current, "m-alice")).toEqual([{ memberId: "m-self", since: "start" }]);
  });

  it("finds the time a person starts to read", () => {
    const messages = [
      { sequence: 1, message: { createdAt: "a" } },
      { sequence: 5, message: { createdAt: "b" } },
    ];
    expect(sinceMessageTime("start", messages)).toBeNull();
    expect(sinceMessageTime(3, messages)).toBe("b");
    expect(sinceMessageTime(9, messages)).toBeNull();
  });
});
