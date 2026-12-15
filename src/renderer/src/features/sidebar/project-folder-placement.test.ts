import { type SidebarLayoutSnapshot, sidebarFolderParents } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  dropFolder,
  folderPlacementKey,
  mergeProjectFolders,
  type ProjectFolder,
  type ProjectFolderPlacements,
  planFolderNest,
} from "./project-folder-placement";

const folderA = "11111111-1111-4111-8111-111111111111";

function base(): SidebarLayoutSnapshot {
  return {
    revision: 1,
    sections: [{ id: folderA, name: "Team" }],
    order: ["people", folderA, "unassigned"],
    agentAssignments: {},
    agentOrder: [],
  };
}

const projects: ProjectFolder[] = [
  { projectId: "p1", sectionId: "project:p1", name: "Website" },
  { projectId: "p2", sectionId: "project:p2", name: "Shop" },
];

describe("project folder placement", () => {
  it("puts a project inside another project", () => {
    const placements: ProjectFolderPlacements = { p2: { parentId: "project:p1", beforeSectionId: null } };
    const merged = mergeProjectFolders(base(), projects, placements);
    expect(sidebarFolderParents(merged).get("project:p2")).toBe("project:p1");
    expect(merged.order.indexOf("project:p2")).toBeGreaterThan(merged.order.indexOf("project:p1"));
  });

  it("shows a project at the top level again when its parent project is gone", () => {
    const placements: ProjectFolderPlacements = { p2: { parentId: "project:gone", beforeSectionId: null } };
    const merged = mergeProjectFolders(base(), projects, placements);
    expect(sidebarFolderParents(merged).has("project:p2")).toBe(false);
  });

  it("puts a server folder inside a project and takes it out again", () => {
    const placements: ProjectFolderPlacements = {
      [folderPlacementKey(folderA)]: { parentId: "project:p1", beforeSectionId: null },
    };
    const merged = mergeProjectFolders(base(), projects, placements);
    expect(sidebarFolderParents(merged).get(folderA)).toBe("project:p1");
    expect(merged.order.filter((id) => id === folderA)).toHaveLength(1);

    const out = dropFolder(merged, new Set(["project:p1", "project:p2"]), {
      sectionId: folderA,
      parentId: null,
      beforeSectionId: null,
    });
    expect(out.placements.has(folderA)).toBe(false);
  });

  it("does not show a cycle of two projects", () => {
    const placements: ProjectFolderPlacements = {
      p1: { parentId: "project:p2", beforeSectionId: null },
      p2: { parentId: "project:p1", beforeSectionId: null },
    };
    const parents = sidebarFolderParents(mergeProjectFolders(base(), projects, placements));
    expect(parents.has("project:p1") && parents.has("project:p2")).toBe(false);
  });

  it("saves the place of a project that is dropped in a project", () => {
    const merged = mergeProjectFolders(base(), projects, {});
    const placed = dropFolder(merged, new Set(["project:p1", "project:p2"]), {
      sectionId: "project:p2",
      parentId: "project:p1",
      beforeSectionId: null,
    });
    expect(placed.placements.get("project:p2")).toEqual({ parentId: "project:p1", beforeSectionId: null });
  });

  it("plans a folder move into a project and back out", () => {
    const ids = new Set(["project:p1", "project:p2"]);
    const into = planFolderNest(mergeProjectFolders(base(), projects, {}), ids, {
      sectionId: folderA,
      parentId: "project:p1",
      beforeSectionId: null,
    });
    expect(into.server).toEqual({ sectionId: folderA, parentId: null, beforeSectionId: null });
    expect(into.placements.get(folderA)).toEqual({ parentId: "project:p1", beforeSectionId: null });

    const saved: ProjectFolderPlacements = {
      [folderPlacementKey(folderA)]: { parentId: "project:p1", beforeSectionId: null },
    };
    const out = planFolderNest(mergeProjectFolders(base(), projects, saved), ids, {
      sectionId: folderA,
      parentId: null,
      beforeSectionId: null,
    });
    expect(out.removed).toEqual([folderA]);
    expect(out.server).toEqual({ sectionId: folderA, parentId: null, beforeSectionId: null });
  });

  it("plans a project move into another project without a server change", () => {
    const plan = planFolderNest(mergeProjectFolders(base(), projects, {}), new Set(["project:p1", "project:p2"]), {
      sectionId: "project:p2",
      parentId: "project:p1",
      beforeSectionId: null,
    });
    expect(plan.server).toBeNull();
    expect(plan.placements.get("project:p2")).toEqual({ parentId: "project:p1", beforeSectionId: null });
  });
});
