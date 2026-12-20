import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import { PROJECT_SHARE_LIMITS, projectShareLimitPassed, type SetProjectSharingInput } from "@codebot/contracts/ipc";
import { PROJECT_SHARING_CODECS, PROJECT_SHARING_ROUTES } from "@codebot/contracts/team-protocol/project-sharing-v1";
import { sourceText } from "@codebot/i18n/source";
import { describe, expect, it } from "vitest";
import { parseSetProjectSharing } from "../main/ipc/project-inputs";
import { JSON_LIMIT } from "../main/team-api/request-helpers";
import {
  decodeProjectDetail,
  decodeProjectShareChatsPage,
  decodeProjectSharing,
  decodeProjectSharingChangedEvent,
  decodeProjectSummary,
} from "./project-decoding";

const summary = {
  id: "project-1",
  name: "Web shop",
  color: null,
  mainFolder: "/srv/web-shop",
  additionalFolders: [],
  accessLevel: "normal",
  defaultRuntime: null,
  replyRule: null,
  instructions: "",
  agentIds: ["agent-1"],
  ownerId: null,
  createdAt: "2026-12-17T10:00:00.000Z",
  updatedAt: "2026-12-17T10:00:00.000Z",
  archivedAt: null,
};

const summarySharing = { myLevel: "chat", shared: true, chats: "picked", ownerName: "Olga Petrova" };

const agent = {
  id: "agent-1",
  projectId: "project-1",
  name: "Ada",
  role: "",
  instructions: "",
  runtime: { provider: "codex", model: "gpt-5", reasoningEffort: "medium" },
  avatarSeed: "agent-1",
  avatarHue: null,
  avatarColor: null,
  chatCount: 2,
};

const sharing = {
  projectId: "project-1",
  revision: 7,
  everyone: null,
  members: [{ memberId: "member-1", level: "chat", chats: { all: false, main: ["agent-1"], tasks: ["task-1"] } }],
  started: [{ memberId: "member-1", tasks: ["task-2"], hidden: [] }],
  trustedFullAccess: false,
  exposure: {
    folderLock: "normal",
    unlockedAgents: 0,
    autoApproveAgents: 1,
    needsTrust: false,
    remoteScreenAllMembers: false,
    otherAccess: [{ memberId: null, agents: 1, highest: "view" }],
  },
};

const chat = {
  agentId: "agent-1",
  taskId: null,
  title: "",
  updatedAt: null,
  archived: false,
  origin: "main",
  startedBy: [],
};

describe("project sharing payloads", () => {
  it("reads a summary with, without and beside unknown sharing fields", () => {
    expect(decodeProjectSummary(summary)).toEqual(summary);
    const shared = { ...summary, sharing: summarySharing };
    expect(decodeProjectSummary(shared)).toEqual(shared);
    const later = { ...shared, laterField: 1, sharing: { ...summarySharing, laterField: 1 } };
    expect(decodeProjectSummary(later)).toEqual(later);
  });

  it("reads the leave mark of a summary and refuses a wrong one", () => {
    for (const canLeave of [true, false]) {
      const marked = { ...summary, sharing: { ...summarySharing, canLeave } };
      expect(decodeProjectSummary(marked)).toEqual(marked);
    }
    expect(() => decodeProjectSummary({ ...summary, sharing: { ...summarySharing, canLeave: "no" } })).toThrow(
      "project response",
    );
  });

  it.each([
    null,
    true,
    { ...summarySharing, myLevel: "none" },
    { ...summarySharing, shared: "yes" },
    { ...summarySharing, chats: "some" },
    { ...summarySharing, ownerName: 7 },
  ])("refuses the summary sharing value %j", (value) => {
    expect(() => decodeProjectSummary({ ...summary, sharing: value })).toThrow("project response");
  });

  it("reads the main chat mark of an agent and refuses a wrong one", () => {
    const detail = { project: summary, agents: [{ ...agent, mainChatShared: false }], folders: [] };
    expect(decodeProjectDetail(detail)).toEqual(detail);
    expect(() => decodeProjectDetail({ ...detail, agents: [{ ...agent, mainChatShared: "no" }] })).toThrow(
      "project detail response",
    );
  });

  it("reads the sharing list, the chat page and the event", () => {
    expect(decodeProjectSharing(sharing)).toEqual(sharing);
    expect(decodeProjectSharing({ ...sharing, damaged: true })).toEqual({ ...sharing, damaged: true });
    const page = { chats: [chat], nextCursor: null, total: 1 };
    expect(decodeProjectShareChatsPage(page)).toEqual(page);
    const event = { serverId: "local", projectId: "project-1" };
    expect(decodeProjectSharingChangedEvent(event)).toEqual(event);
  });

  it("refuses a sharing list, a chat page and an event with a wrong value", () => {
    const member = sharing.members[0];
    expect(() => decodeProjectSharing({ ...sharing, damaged: false })).toThrow("project sharing response");
    expect(() => decodeProjectSharing({ ...sharing, members: [{ ...member, level: "owner" }] })).toThrow(
      "project sharing response",
    );
    expect(() => decodeProjectSharing({ ...sharing, members: [{ ...member, chats: { all: false } }] })).toThrow(
      "project sharing response",
    );
    expect(() => decodeProjectSharing({ ...sharing, exposure: null })).toThrow("project sharing response");
    expect(() =>
      decodeProjectShareChatsPage({ chats: [{ ...chat, origin: "routine" }], nextCursor: null, total: 1 }),
    ).toThrow("project share chats response");
    expect(() => decodeProjectSharingChangedEvent({ serverId: "local" })).toThrow("project sharing event");
  });
});

const longId = (kind: string, index: number) =>
  `${kind}-${String(index).padStart(8, "0")}`.padStart(INPUT_LIMITS.identifier, "x");

function largestShare(chats: number): SetProjectSharingInput {
  let next = 0;
  let left = chats;
  const take = (count: number) => {
    const ids = Array.from({ length: Math.min(count, left) }, () => longId("chat", next++));
    left -= ids.length;
    return ids;
  };
  const entry = () => ({
    level: "chat" as const,
    chats: { all: false as const, main: take(16), tasks: take(PROJECT_SHARE_LIMITS.chatsPerEntry - 16) },
  });
  const everyone = entry();
  const members = Array.from({ length: PROJECT_SHARE_LIMITS.members }, (_, index) => ({
    memberId: longId("member", index),
    ...entry(),
  }));
  const hiddenStarted = Array.from({ length: PROJECT_SHARE_LIMITS.members }, (_, index) => ({
    memberId: longId("member", index),
    hidden: take(PROJECT_SHARE_LIMITS.chatsPerEntry),
  }));
  return {
    projectId: longId("project", 0),
    revision: Number.MAX_SAFE_INTEGER,
    everyone,
    members,
    hiddenStarted,
    trustFullAccess: false,
  };
}

describe("project sharing limits", () => {
  it("sends the largest allowed share with the longest ids within the body and node limits", () => {
    const input = largestShare(PROJECT_SHARE_LIMITS.chatsPerProject);
    expect(projectShareLimitPassed(input)).toBeNull();
    expect(parseSetProjectSharing(input)).toEqual(input);
    const body = { input };
    expect(Buffer.byteLength(JSON.stringify(body))).toBeLessThanOrEqual(JSON_LIMIT);
    const codec = PROJECT_SHARING_CODECS.get(PROJECT_SHARING_ROUTES.setSharing);
    expect(codec?.request(body)).toEqual(body);
  });

  it("names the limit that a share passes", () => {
    const total = largestShare(PROJECT_SHARE_LIMITS.chatsPerProject + 1);
    expect(projectShareLimitPassed(total)).toBe("chatsPerProject");
    expect(() => parseSetProjectSharing(total)).toThrow(
      sourceText("error.project.sharingProjectChatLimit", { limit: PROJECT_SHARE_LIMITS.chatsPerProject }),
    );
    const tasks = Array.from({ length: PROJECT_SHARE_LIMITS.chatsPerEntry }, (_, index) => `task-${index}`);
    const entry = { level: "chat" as const, chats: { all: false as const, main: ["agent-1"], tasks } };
    const one = { projectId: "project-1", revision: 1, everyone: entry, members: [] };
    expect(projectShareLimitPassed(one)).toBe("chatsPerEntry");
    expect(() => parseSetProjectSharing(one)).toThrow(
      sourceText("error.project.sharingEntryChatLimit", { limit: PROJECT_SHARE_LIMITS.chatsPerEntry }),
    );
    const members = Array.from({ length: PROJECT_SHARE_LIMITS.members + 1 }, (_, index) => ({
      memberId: `member-${index}`,
      level: "view" as const,
      chats: { all: true as const },
    }));
    const people = { projectId: "project-1", revision: 1, everyone: null, members };
    expect(projectShareLimitPassed(people)).toBe("members");
    expect(() => parseSetProjectSharing(people)).toThrow(
      sourceText("error.project.sharingLimit", { limit: PROJECT_SHARE_LIMITS.members }),
    );
  });

  it("refuses a sharing answer over a limit", () => {
    const tasks = Array.from({ length: PROJECT_SHARE_LIMITS.chatsPerEntry }, (_, index) => `task-${index}`);
    const member = { memberId: "member-1", level: "chat", chats: { all: false, main: ["agent-1"], tasks } };
    expect(() => decodeProjectSharing({ ...sharing, members: [member] })).toThrow("project sharing response");
  });
});
