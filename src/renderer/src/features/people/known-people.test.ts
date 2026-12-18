import { describe, expect, it } from "vitest";
import { collectKnownPeople, suggestPeople } from "./known-people";

const member = (email: string | null, name: string | null, disabled = false) => ({
  email,
  name,
  avatarUrl: null,
  disabled,
});

describe("people suggestions", () => {
  const known = collectKnownPeople(
    [
      { members: [member("Ann@example.test", "Ann Lee"), member("me@example.test", "Me")], invites: [] },
      {
        members: [member("ann@example.test", null), member("gone@example.test", "Gone", true), member(null, "No mail")],
        invites: [{ email: "ben@example.test" }, { email: null }],
      },
    ],
    "ME@example.test",
  );

  it("keeps each person once and leaves out the user, removed members and links without an email", () => {
    expect(known).toEqual([
      { email: "ann@example.test", name: "Ann Lee", avatarUrl: null },
      { email: "ben@example.test", name: null, avatarUrl: null },
    ]);
  });

  it("matches the name and the email while the user types", () => {
    const emails = (query: string) =>
      suggestPeople({ query, known, taken: new Set() }).known.map((person) => person.email);
    expect(emails("an")).toEqual(["ann@example.test"]);
    expect(emails("LEE")).toEqual(["ann@example.test"]);
    expect(emails("be")).toEqual(["ben@example.test"]);
    expect(emails("example")).toEqual(["ann@example.test", "ben@example.test"]);
    expect(emails("")).toEqual([]);
  });

  it("says nothing about an unknown person until the address is complete", () => {
    const invite = (query: string) => suggestPeople({ query, known, taken: new Set() }).invite;
    expect(["zoe", "zoe@", "zoe@example", "zoe@example."].map(invite)).toEqual([null, null, null, null]);
    expect(invite(" Zoe@Example.test ")).toBe("zoe@example.test");
    expect(invite("ann@example.test")).toBeNull();
  });

  it("offers nobody twice", () => {
    expect(suggestPeople({ query: "ann@example.test", known, taken: new Set(["ann@example.test"]) })).toEqual({
      known: [],
      invite: null,
    });
  });
});
