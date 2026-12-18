import type { SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { chatPlacementKey, mergeChatPlacements, withChatPlacement } from "./chat-project-placement";

const project = "project:p1";
const base: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [{ id: project, name: "Hexis" }],
  order: ["people", project, "unassigned"],
  agentAssignments: { a1: project, a2: project },
  agentOrder: ["a1", "a2", "g1", "x"],
};
const projects = new Set([project]);
const channels = new Set(["g1"]);

describe("chats in a project", () => {
  it("shows a group chat under its project and changes nothing else", () => {
    const placements = withChatPlacement({}, "g1", { projectSectionId: project, beforeChatId: null });
    const merged = mergeChatPlacements(base, projects, channels, placements);
    expect(merged.agentAssignments).toEqual({ a1: project, a2: project, g1: project });
    expect(base.agentAssignments).toEqual({ a1: project, a2: project });
    expect(merged.agentOrder.filter((id) => ["a1", "a2", "g1"].includes(id))).toEqual(["a1", "a2", "g1"]);
  });
  it("puts a chat exactly before another one, agent or group chat", () => {
    let placements = withChatPlacement({}, "g1", { projectSectionId: project, beforeChatId: "a2" });
    let merged = mergeChatPlacements(base, projects, channels, placements);
    const inProject = (layout: SidebarLayoutSnapshot) =>
      layout.agentOrder.filter((id) => layout.agentAssignments[id] === project);
    expect(inProject(merged)).toEqual(["a1", "g1", "a2"]);
    placements = withChatPlacement(placements, "a2", { projectSectionId: project, beforeChatId: "a1" });
    merged = mergeChatPlacements(base, projects, channels, placements);
    expect(inProject(merged)).toEqual(["g1", "a2", "a1"]);
  });
  it("puts a chat first and handles a chain of places", () => {
    const placements = withChatPlacement(
      withChatPlacement({}, "g1", { projectSectionId: project, beforeChatId: "a1" }),
      "a2",
      { projectSectionId: project, beforeChatId: "g1" },
    );
    const merged = mergeChatPlacements(base, projects, channels, placements);
    expect(merged.agentOrder.filter((id) => merged.agentAssignments[id] === project)).toEqual(["a2", "g1", "a1"]);
  });
  it("sends the chat back when the project is gone or hidden", () => {
    const placements = withChatPlacement({}, "g1", { projectSectionId: project, beforeChatId: null });
    expect(mergeChatPlacements(base, new Set(), channels, placements)).toBe(base);
  });
  it("keeps an old layout and an unrelated key as they are", () => {
    expect(mergeChatPlacements(base, projects, channels, {})).toBe(base);
    expect(
      mergeChatPlacements(base, projects, channels, { "folder:x": { parentId: null, beforeSectionId: null } }),
    ).toBe(base);
    expect(chatPlacementKey("g1")).toBe("chat:g1");
  });
  it("removes a place", () => {
    const placements = withChatPlacement({}, "g1", { projectSectionId: project, beforeChatId: null });
    expect(withChatPlacement(placements, "g1", null)).toEqual({});
  });
});
