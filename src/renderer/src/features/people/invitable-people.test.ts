import type { DirectoryPerson } from "@codebot/contracts/chat-invitations";
import { describe, expect, it } from "vitest";
import { buildInviteRows, enterTarget, mergeInvitablePeople, sortRowsByOrder } from "./invitable-people";

function person(userId: string, email: string, name: string | null, known = false): DirectoryPerson {
  return { userId, email, name, avatarUrl: null, known, unconfirmed: false };
}

const DIRECTORY = [
  person("u1", "dana@example.test", "Dana Test", true),
  person("u2", "jordan@example.test", "Jordan Test"),
  person("u3", "lee@example.test", "Lee Test"),
];

function merged(extra: Partial<Parameters<typeof mergeInvitablePeople>[0]> = {}) {
  return mergeInvitablePeople({
    directory: DIRECTORY,
    known: [],
    earlier: [],
    ownEmail: null,
    taken: new Set(),
    ...extra,
  });
}

describe("mergeInvitablePeople", () => {
  it("puts people you know first and sorts by name", () => {
    expect(merged().map((entry) => entry.name)).toEqual(["Dana Test", "Jordan Test", "Lee Test"]);
    expect(merged().map((entry) => entry.group)).toEqual(["known", "codebot", "codebot"]);
  });

  it("removes doubles by account, then by email, and keeps the account ID", () => {
    const list = merged({
      directory: [...DIRECTORY, person("u1", "dana2@example.test", "Dana Again")],
      known: [{ email: "JORDAN@example.test", name: null, avatarUrl: null }],
    });
    expect(list.filter((entry) => entry.userId === "u1")).toHaveLength(1);
    const jordan = list.find((entry) => entry.email === "jordan@example.test");
    expect(jordan).toMatchObject({ userId: "u2", group: "known", name: "Jordan Test" });
    expect(list).toHaveLength(3);
  });

  it("leaves out oneself and people in the chat", () => {
    const list = merged({ ownEmail: "Dana@example.test", taken: new Set(["lee@example.test"]) });
    expect(list.map((entry) => entry.email)).toEqual(["jordan@example.test"]);
  });

  it("still marks an email that is not confirmed when the address is known from elsewhere", () => {
    const list = merged({
      directory: [{ ...person("u9", "sam@example.test", "Sam Test"), unconfirmed: true }],
      known: [{ email: "sam@example.test", name: "Sam", avatarUrl: null }],
    });
    expect(list).toMatchObject([{ userId: "u9", unconfirmed: true }]);
  });

  it("keeps an earlier invitation as a person you know", () => {
    const list = merged({ earlier: [{ email: "robin@example.test", name: null, avatarUrl: null }] });
    expect(list.find((entry) => entry.email === "robin@example.test")).toMatchObject({ group: "known", userId: null });
  });
});

describe("buildInviteRows", () => {
  const people = merged();
  const build = (search: string, taken: string[] = []) =>
    buildInviteRows({ members: [], people, search, taken: new Set(taken) });

  it("lists everybody before anything is typed", () => {
    const result = build("");
    expect(result.rows).toHaveLength(3);
    expect(result.typedEmail).toBeNull();
  });

  it("filters by name or email", () => {
    expect(build("jor").rows.map((row) => row.name)).toEqual(["Jordan Test"]);
    expect(build("zzz").rows).toEqual([]);
  });

  it("offers one row for a full new email", () => {
    const result = build("Robin@Example.Test");
    expect(result.rows).toHaveLength(1);
    expect(result.rows[0]).toMatchObject({ kind: "typed", email: "robin@example.test" });
  });

  it("does not offer a typed email that is listed or already in the chat", () => {
    expect(build("lee@example.test").rows.map((row) => row.kind)).toEqual(["person"]);
    const inChat = build("sam@example.test", ["sam@example.test"]);
    expect(inChat.rows).toEqual([]);
    expect(inChat.alreadyIn).toBe(true);
  });

  it("shows a team member as a member row and hides the same person as an account", () => {
    const result = buildInviteRows({
      members: [{ memberId: "member-1", name: "Dana Team", email: "dana@example.test" }],
      people,
      search: "",
      taken: new Set(),
    });
    expect(result.rows.filter((row) => row.email === "dana@example.test")).toMatchObject([{ kind: "member" }]);
  });
});

describe("enterTarget", () => {
  const people = merged();
  const target = (search: string) =>
    enterTarget(buildInviteRows({ members: [], people, search, taken: new Set() }), search);

  it("chooses nothing for an empty search", () => {
    expect(target("")).toBeNull();
  });

  it("chooses the only row", () => {
    expect(target("jor")?.name).toBe("Jordan Test");
  });

  it("chooses nothing when several rows match", () => {
    expect(target("test")).toBeNull();
  });

  it("chooses a complete email", () => {
    expect(target("robin@example.test")?.kind).toBe("typed");
    expect(target("lee@example.test")?.userId).toBe("u3");
  });

  it("sends a typed email that is not confirmed as an email, and a typed name to the account", () => {
    const directory = [{ ...person("u9", "sam@example.test", "Sam Test"), unconfirmed: true }];
    const unconfirmed = merged({ directory });
    const pick = (search: string) =>
      enterTarget(buildInviteRows({ members: [], people: unconfirmed, search, taken: new Set() }), search);
    expect(pick("sam@example.test")).toMatchObject({ email: "sam@example.test", userId: null });
    expect(pick("sam")?.userId).toBe("u9");
  });
});

describe("sortRowsByOrder", () => {
  it("keeps the old order and puts new rows last", () => {
    const people = merged();
    const rows = buildInviteRows({ members: [], people, search: "", taken: new Set() }).rows;
    const [first, second, third] = rows;
    if (!first || !second || !third) throw new Error("rows");
    const sorted = sortRowsByOrder([first, second, third], [third.key, first.key]);
    expect(sorted.map((row) => row.key)).toEqual([third.key, first.key, second.key]);
  });
});

describe("people who wait for the owner", () => {
  it("marks a waiting person in the rows, and no other person", () => {
    const waiting = { ...person("u9", "wes@example.test", "Wes Test"), access: "waiting" as const };
    const list = mergeInvitablePeople({
      directory: [...DIRECTORY, waiting],
      known: [],
      earlier: [],
      ownEmail: null,
      taken: new Set(),
    });
    expect(list.filter((entry) => entry.notAllowed).map((entry) => entry.userId)).toEqual(["u9"]);
    const rows = buildInviteRows({ members: [], people: list, search: "", taken: new Set() });
    expect(rows.rows.filter((row) => row.notAllowed).map((row) => row.userId)).toEqual(["u9"]);
  });
});
