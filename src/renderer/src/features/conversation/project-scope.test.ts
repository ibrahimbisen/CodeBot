import type { ProjectAgent, ProjectDetail, ProjectSummary, ProjectSummarySharing } from "@codebot/contracts/ipc";
import { afterEach, describe, expect, it } from "vitest";
import {
  agentProjectScope,
  chatOpen,
  mainChatClosed,
  mainChatReadable,
  memberAgentLevel,
  memberBelowManage,
  publishMemberLevels,
  publishProjectScope,
  scopedAgent,
  viewOnlyAgent,
} from "./project-scope";

function project(id: string, agentIds: string[], sharing?: ProjectSummarySharing): ProjectSummary {
  return {
    id,
    name: `Project ${id}`,
    color: null,
    mainFolder: "/work",
    additionalFolders: [],
    accessLevel: "normal",
    defaultRuntime: null,
    replyRule: null,
    instructions: "",
    agentIds,
    ...(sharing ? { sharing } : {}),
    ownerId: null,
    createdAt: "",
    updatedAt: "",
    archivedAt: null,
  };
}

function agent(id: string, value: Partial<ProjectAgent> = {}): ProjectAgent {
  return {
    id,
    projectId: "p1",
    name: id,
    role: "Developer",
    instructions: "",
    runtime: { provider: "claude", model: "claude-sonnet-4-5", reasoningEffort: "medium" },
    avatarSeed: id,
    avatarHue: null,
    avatarColor: null,
    chatCount: 0,
    ...value,
  };
}

function detail(summary: ProjectSummary, agents: ProjectAgent[]): ProjectDetail {
  return { project: summary, agents, folders: [] };
}

const member = (value: Partial<ProjectSummarySharing>): ProjectSummarySharing => ({
  myLevel: "chat",
  shared: true,
  chats: "all",
  ownerName: "Anna",
  ...value,
});

let stop: (() => void) | undefined;
function publish(projects: ProjectSummary[], details: ProjectDetail[] = []) {
  stop?.();
  stop = publishProjectScope({
    serverId: "s",
    projects: () => projects,
    detail: (id) => details.find((entry) => entry.project.id === id),
  });
}
afterEach(() => stop?.());

describe("the scope of an agent for a member", () => {
  it("leaves a normal user alone: no source, an owner, an old host", () => {
    for (const id of ["a1", null, undefined]) {
      expect(scopedAgent(id)).toBe(false);
      expect(mainChatClosed(id)).toBe(false);
      expect(viewOnlyAgent(id)).toBe(false);
      expect(mainChatReadable(id)).toBe(true);
      expect(chatOpen(id, null)).toBe(true);
      expect(memberBelowManage(id)).toBe(false);
    }
    publish([project("p1", ["a1"], member({ myLevel: "owner", chats: "all" })), project("p2", ["a2"])]);
    for (const id of ["a1", "a2", "unknown"]) {
      expect(agentProjectScope(id)).toBeNull();
      expect(scopedAgent(id)).toBe(false);
      expect(mainChatReadable(id)).toBe(true);
    }
  });

  it("knows a view member with all chats", () => {
    publish([project("p1", ["a1"], member({ myLevel: "view" }))]);
    expect(viewOnlyAgent("a1")).toBe(true);
    expect(memberBelowManage("a1")).toBe(true);
    expect(scopedAgent("a1")).toBe(false);
    expect(mainChatReadable("a1")).toBe(true);
  });

  it("does not call a manager below manage", () => {
    publish([project("p1", ["a1"], member({ myLevel: "manage" }))]);
    expect(memberBelowManage("a1")).toBe(false);
    expect(viewOnlyAgent("a1")).toBe(false);
  });

  it("waits for the host before it says that a picked main chat is open", () => {
    publish([project("p1", ["a1"], member({ chats: "picked" }))]);
    expect(scopedAgent("a1")).toBe(true);
    expect(mainChatClosed("a1")).toBe(false);
    expect(mainChatReadable("a1")).toBe(false);
    expect(chatOpen("a1", null)).toBe(false);
  });

  it("closes a main chat that the host marks closed and keeps the threads open", () => {
    const summary = project("p1", ["a1", "a2"], member({ chats: "picked" }));
    publish(
      [summary],
      [detail(summary, [agent("a1", { mainChatShared: false, chatCount: 2 }), agent("a2", { chatCount: 1 })])],
    );
    expect(mainChatClosed("a1")).toBe(true);
    expect(mainChatReadable("a1")).toBe(false);
    expect(chatOpen("a1", null)).toBe(false);
    expect(chatOpen("a1", "t1")).toBe(true);
    expect(chatOpen("a1", "t1", false)).toBe(false);
    expect(mainChatClosed("a2")).toBe(false);
    expect(mainChatReadable("a2")).toBe(true);
    expect(agentProjectScope("a1")).toMatchObject({ chatCount: 3, ownerName: "Anna", projectName: "Project p1" });
  });

  it("knows an agent that the server opens only for reading", () => {
    const levels = new Map([
      ["reader", "view"],
      ["chat", "chat"],
      ["all", "manage"],
    ] as const);
    const end = publishMemberLevels((id) => [...levels].find(([agentId]) => agentId === id)?.[1]);
    expect(["reader", "chat", "all", "unknown", null].map((id) => viewOnlyAgent(id))).toEqual([
      true,
      false,
      false,
      false,
      false,
    ]);
    expect(memberAgentLevel("all")).toBe("manage");
    end();
    expect(viewOnlyAgent("reader")).toBe(false);
    expect(memberAgentLevel("all")).toBeUndefined();
  });

  it("stops the publication of an older source only", () => {
    const first = publishProjectScope({ serverId: "s", projects: () => [], detail: () => undefined });
    const second = publishProjectScope({
      serverId: "t",
      projects: () => [project("p1", ["a1"], member({ myLevel: "view" }))],
      detail: () => undefined,
    });
    first();
    expect(viewOnlyAgent("a1")).toBe(true);
    second();
    expect(viewOnlyAgent("a1")).toBe(false);
  });
});
