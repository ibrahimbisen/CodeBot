import type { TeamPresenceMember } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { ownerNameOf, serverNamesWithOwners } from "./server-owner-names";

const text = {
  own: (name: string) => `${name} (yours)`,
  withOwner: (name: string, owner: string) => `${name} (${owner})`,
};

describe("the names of servers with the same name", () => {
  it("adds the owner only when two servers have the same name", () => {
    const servers = [
      { id: "local", name: "MacBook Pro", kind: "local" as const },
      { id: "ada", name: "macbook pro", kind: "remote" as const },
      { id: "ben", name: "Studio", kind: "remote" as const },
      { id: "new", name: "MacBook Pro", kind: "remote" as const },
    ];
    const names = serverNamesWithOwners(servers, { ada: "Ada Owner", ben: "Ben" }, text);
    expect(names.get("local")).toBe("MacBook Pro (yours)");
    expect(names.get("ada")).toBe("macbook pro (Ada Owner)");
    expect(names.get("ben")).toBe("Studio");
    expect(names.get("new")).toBe("MacBook Pro");
  });

  it("reads the name of the owner from the people of the server", () => {
    const person = (id: string, name: string, role: TeamPresenceMember["role"]): TeamPresenceMember => ({
      id,
      username: `${id}@example.test`,
      name,
      email: null,
      role,
      disabled: false,
      createdAt: "",
      online: true,
      typingAgentId: null,
    });
    const members = [person("m1", "Ann Member", "member"), person("m2", "Ada Owner", "owner")];
    expect(ownerNameOf({ serverId: "s1", updatedAt: "", members })).toBe("Ada Owner");
    expect(ownerNameOf({ serverId: "s1", updatedAt: "", members: [] })).toBeNull();
  });
});
