import type { SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { MessageCirclePlus, Settings, Trash2 } from "@codebot/ui";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { STORY_AGENTS, STORY_DIRECT_THREADS, STORY_PRESENCE } from "../../preview/fixtures";

const projectSectionId = "project:p1";
const folderId = "11111111-1111-4111-8111-111111111111";

function layout(): SidebarLayoutSnapshot {
  return {
    revision: 1,
    sections: [
      { id: projectSectionId, name: "Website" },
      { id: folderId, name: "Core team" },
    ],
    order: ["people", projectSectionId, folderId, "unassigned"],
    agentAssignments: { [STORY_AGENTS[0]?.id ?? "a"]: projectSectionId },
    agentOrder: STORY_AGENTS.map((agent) => agent.id),
  };
}

function mount() {
  return render(() => (
    <Sidebar
      serverName="Local"
      onOpenServerSettings={vi.fn()}
      agents={STORY_AGENTS}
      activeAgentId=""
      people={STORY_PRESENCE.members}
      directThreads={STORY_DIRECT_THREADS}
      activeDirectMemberId={null}
      agentStates={{}}
      agentMoods={{}}
      layout={layout()}
      foldersSupported
      collapsedSectionIds={[]}
      onMutateLayout={async () => undefined}
      onToggleSection={vi.fn()}
      sectionMenu={(sectionId) =>
        sectionId === projectSectionId
          ? [
              { id: "new-chat", label: "New chat", icon: MessageCirclePlus, onSelect: vi.fn() },
              { id: "settings", label: "Project settings", icon: Settings, onSelect: vi.fn() },
              { id: "delete-project", label: "Delete project", icon: Trash2, danger: true, onSelect: vi.fn() },
            ]
          : []
      }
      lockedSectionIds={new Set([projectSectionId])}
      pinnedItems={[]}
      peopleOrder={[]}
      onPin={vi.fn()}
      onUnpin={vi.fn()}
      onReorderPinned={vi.fn()}
      onReorderPeople={vi.fn()}
      onSelectAgent={vi.fn()}
      onSelectPerson={vi.fn()}
      onCreateAgent={vi.fn()}
      onEditAgent={vi.fn()}
      onDeleteAgent={async () => undefined}
      compact={false}
      onExpand={vi.fn()}
      onOpenSearch={vi.fn()}
      onOpenMarketplace={vi.fn()}
    />
  ));
}

describe("project folder context menu", () => {
  it("opens the project menu on a right click", async () => {
    mount();
    const header = (await screen.findByText("Website")).closest("button");
    if (!header) throw new Error("no project folder header");
    fireEvent.contextMenu(header, { clientX: 10, clientY: 10 });
    expect(await screen.findByText("Project settings")).toBeInTheDocument();
    // An open menu must not make the rest of the window unclickable (a modal menu sets this).
    expect(document.body.style.pointerEvents).not.toBe("none");
  });

  it("offers rename, move and delete for a project", async () => {
    mount();
    const header = (await screen.findByText("Website")).closest("button");
    if (!header) throw new Error("no project folder header");
    fireEvent.contextMenu(header, { clientX: 10, clientY: 10 });
    expect(await screen.findByText("Delete project")).toBeInTheDocument();
    expect(screen.getByText("Rename")).toBeInTheDocument();
    expect(screen.getByText("Move to")).toBeInTheDocument();
    expect(screen.getByText("Move down")).toBeInTheDocument();
    // The folder delete (which keeps the agents in the list) is not offered for a project.
    expect(screen.queryByText("Delete")).toBeNull();
  });
});
