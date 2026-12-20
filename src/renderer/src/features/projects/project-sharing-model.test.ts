import type { ProjectSharing } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  chatCount,
  draftIsDirty,
  draftOf,
  draftToInput,
  levelLabelKey,
  limitOf,
  needsConfirm,
  noticeLines,
  PICK_NOTHING,
  rebase,
  rowWarning,
  savePrompts,
  setEntryLevel,
  trustNeeded,
} from "./project-sharing-model";

function sharing(overrides: Partial<ProjectSharing> = {}): ProjectSharing {
  return {
    projectId: "p1",
    revision: 3,
    everyone: null,
    members: [],
    started: [],
    trustedFullAccess: false,
    exposure: {
      folderLock: "normal",
      unlockedAgents: 0,
      autoApproveAgents: 0,
      needsTrust: false,
      remoteScreenAllMembers: false,
      otherAccess: [],
    },
    ...overrides,
  };
}

describe("project sharing draft", () => {
  it("starts clean and turns dirty after a change", () => {
    const stored = sharing({ members: [{ memberId: "ben", level: "view", chats: { all: true } }] });
    const draft = draftOf(stored);
    expect(draftIsDirty(stored, draft)).toBe(false);
    const changed = setEntryLevel(draft, "ben", "chat");
    expect(draftIsDirty(stored, changed)).toBe(true);
  });

  it("sends the whole list with the revision that was read", () => {
    const stored = sharing({ members: [{ memberId: "ben", level: "view", chats: { all: true } }] });
    const input = draftToInput(stored, setEntryLevel(draftOf(stored), "ben", "chat"), false);
    expect(input).toEqual({
      projectId: "p1",
      revision: 3,
      everyone: null,
      members: [{ memberId: "ben", level: "chat", chats: { all: true } }],
    });
  });

  it("names a person in hiddenStarted only when the hidden list changed", () => {
    const stored = sharing({ started: [{ memberId: "cy", tasks: ["t1", "t2"], hidden: ["t2"] }] });
    const untouched = draftToInput(stored, draftOf(stored), false);
    expect(untouched.hiddenStarted).toBeUndefined();
    const draft = { ...draftOf(stored), hidden: { cy: ["t1", "t2"] } };
    expect(draftToInput(stored, draft, false).hiddenStarted).toEqual([{ memberId: "cy", hidden: ["t1", "t2"] }]);
    expect(draftIsDirty(stored, draft)).toBe(true);
  });

  it("adds trustFullAccess only when the person confirmed", () => {
    const stored = sharing();
    expect(draftToInput(stored, draftOf(stored), true).trustFullAccess).toBe(true);
    expect(draftToInput(stored, draftOf(stored), false).trustFullAccess).toBeUndefined();
  });

  it("makes manage cover all chats", () => {
    const stored = sharing({ members: [{ memberId: "ben", level: "view", chats: PICK_NOTHING }] });
    const manage = setEntryLevel(draftOf(stored), "ben", "manage");
    expect(manage.members[0]?.chats).toEqual({ all: true });
  });

  it("counts chats of an entry", () => {
    expect(chatCount({ all: true })).toBeNull();
    expect(chatCount({ all: false, main: ["a"], tasks: ["t1", "t2"] })).toBe(3);
    expect(chatCount(PICK_NOTHING)).toBe(0);
  });

  it("reports a limit that the host would refuse", () => {
    const stored = sharing();
    const tasks = Array.from({ length: 2001 }, (_, index) => `t${index}`);
    const draft = {
      ...draftOf(stored),
      members: [{ memberId: "ben", level: "chat" as const, chats: { all: false as const, main: [], tasks } }],
    };
    expect(limitOf(stored, draft)).toBe("chatsPerEntry");
    expect(limitOf(stored, draftOf(stored))).toBeNull();
  });

  it("maps levels to text keys", () => {
    expect(levelLabelKey("view")).toBe("project.sharing.level.view");
    expect(levelLabelKey("none")).toBe("project.sharing.level.none");
  });
});

describe("project sharing warnings", () => {
  const exposure = (overrides: Partial<ProjectSharing["exposure"]> = {}): ProjectSharing["exposure"] => ({
    ...sharing().exposure,
    ...overrides,
  });

  it("warns about a lower level on All chats", () => {
    const stored = sharing({
      exposure: exposure({ otherAccess: [{ memberId: "ben", agents: 2, highest: "manage" }] }),
    });
    const draft = {
      ...draftOf(stored),
      members: [{ memberId: "ben", level: "chat" as const, chats: { all: true as const } }],
    };
    expect(rowWarning(stored, draft, "ben")).toEqual({ kind: "takesAwayLevel", count: 2, level: "chat" });
  });

  it("does not warn when the level is not lower", () => {
    const stored = sharing({ exposure: exposure({ otherAccess: [{ memberId: "ben", agents: 2, highest: "chat" }] }) });
    const draft = {
      ...draftOf(stored),
      members: [{ memberId: "ben", level: "chat" as const, chats: { all: true as const } }],
    };
    expect(rowWarning(stored, draft, "ben")).toBeNull();
  });

  it("warns about picked chats, also for Everyone", () => {
    const stored = sharing({
      exposure: exposure({
        otherAccess: [
          { memberId: "ben", agents: 1, highest: "chat" },
          { memberId: null, agents: 3, highest: "view" },
        ],
      }),
    });
    const draft = {
      ...draftOf(stored),
      everyone: { level: "view" as const, chats: PICK_NOTHING },
      members: [{ memberId: "ben", level: "view" as const, chats: PICK_NOTHING }],
    };
    expect(rowWarning(stored, draft, "ben")).toEqual({ kind: "takesAway", count: 1, level: "view" });
    expect(rowWarning(stored, draft, null)).toEqual({ kind: "takesAwayEveryone", count: 3, level: "view" });
  });

  it("does not warn again for a row that did not change", () => {
    const stored = sharing({
      members: [{ memberId: "ben", level: "view", chats: PICK_NOTHING }],
      exposure: exposure({ otherAccess: [{ memberId: "ben", agents: 1, highest: "chat" }] }),
    });
    expect(rowWarning(stored, draftOf(stored), "ben")).toBeNull();
  });

  it("asks once when Everyone is removed", () => {
    const stored = sharing({ everyone: { level: "view", chats: { all: true } } });
    const draft = { ...draftOf(stored), everyone: null };
    expect(savePrompts(stored, draft)).toEqual([{ kind: "everyoneRemoved" }]);
    expect(needsConfirm(stored, draft)).toBe(true);
    expect(needsConfirm(stored, draftOf(stored))).toBe(false);
  });

  it("says what a removed person falls back to", () => {
    const stored = sharing({
      everyone: { level: "chat", chats: { all: true } },
      members: [{ memberId: "ben", level: "view", chats: PICK_NOTHING }],
    });
    const draft = { ...draftOf(stored), members: [] };
    expect(savePrompts(stored, draft)).toEqual([
      { kind: "fallsBack", memberId: "ben", level: "chat", chats: { all: true } },
    ]);
  });

  it("does not say fallsBack when Everyone gives no more", () => {
    const stored = sharing({
      everyone: { level: "view", chats: { all: true } },
      members: [{ memberId: "ben", level: "chat", chats: { all: true } }],
    });
    expect(savePrompts(stored, { ...draftOf(stored), members: [] })).toEqual([]);
  });
});

describe("project sharing trust and notice", () => {
  it("asks for trust only for a chat or manage entry", () => {
    const stored = sharing({
      exposure: { ...sharing().exposure, needsTrust: true, unlockedAgents: 1 },
    });
    const view = {
      ...draftOf(stored),
      members: [{ memberId: "ben", level: "view" as const, chats: { all: true as const } }],
    };
    const chat = {
      ...draftOf(stored),
      members: [{ memberId: "ben", level: "chat" as const, chats: { all: true as const } }],
    };
    expect(trustNeeded(stored, view)).toEqual([]);
    expect(trustNeeded(stored, chat)).toEqual(["ben"]);
    expect(trustNeeded({ ...stored, trustedFullAccess: true }, chat)).toEqual([]);
  });

  it("builds the notice lines in the order of the plan", () => {
    const exposure = {
      ...sharing().exposure,
      remoteScreenAllMembers: true,
      autoApproveAgents: 2,
      folderLock: "normal" as const,
    };
    const lines = noticeLines(exposure, "chat").map((line) => line.key);
    expect(lines[0]).toBe("project.sharing.pick.notice.screen");
    expect(lines).toContain("project.sharing.pick.notice.lockNormal");
    expect(lines).toContain("project.sharing.pick.notice.autoApprove");
    expect(lines).toContain("project.sharing.pick.notice.approve");
    expect(lines).toContain("project.sharing.pick.notice.tools");
    const viewLines = noticeLines({ ...exposure, remoteScreenAllMembers: false }, "view").map((line) => line.key);
    expect(viewLines).not.toContain("project.sharing.pick.notice.approve");
    expect(viewLines).toContain("project.sharing.pick.notice.history");
    expect(viewLines).toContain("project.sharing.pick.notice.channels");
  });

  it("picks the lock line from the lock and the unlocked agents", () => {
    const base = sharing().exposure;
    const key = (overrides: Partial<typeof base>) =>
      noticeLines({ ...base, ...overrides }, "view").find((line) => line.key.includes("notice.lock"))?.key;
    expect(key({ folderLock: "strict" })).toBe("project.sharing.pick.notice.lockStrict");
    expect(key({ folderLock: "normal" })).toBe("project.sharing.pick.notice.lockNormal");
    expect(key({ folderLock: "strict", unlockedAgents: 1 })).toBe("project.sharing.pick.notice.lockOpen");
    expect(key({ folderLock: "open" })).toBe("project.sharing.pick.notice.lockOpen");
  });
});

describe("project sharing rebase", () => {
  it("keeps own changes and takes the changes of others", () => {
    const before = sharing({
      members: [
        { memberId: "ben", level: "view", chats: { all: true } },
        { memberId: "ann", level: "view", chats: { all: true } },
      ],
    });
    const draft = setEntryLevel(draftOf(before), "ben", "chat");
    const after = sharing({
      revision: 4,
      members: [
        { memberId: "ben", level: "view", chats: { all: true } },
        { memberId: "ann", level: "chat", chats: { all: true } },
        { memberId: "cy", level: "view", chats: { all: true } },
      ],
    });
    const next = rebase(before, draft, after);
    expect(next.members.map((row) => [row.memberId, row.level])).toEqual([
      ["ben", "chat"],
      ["ann", "chat"],
      ["cy", "view"],
    ]);
    expect(draftToInput(after, next, false).revision).toBe(4);
  });

  it("keeps a removal that the person made", () => {
    const before = sharing({ members: [{ memberId: "ben", level: "view", chats: { all: true } }] });
    const draft = setEntryLevel(draftOf(before), "ben", "none");
    const after = sharing({ revision: 4, members: before.members });
    expect(rebase(before, draft, after).members).toEqual([]);
  });
});
