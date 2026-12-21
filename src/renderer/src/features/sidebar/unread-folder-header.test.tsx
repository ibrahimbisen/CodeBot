import type { SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { STORY_AGENTS } from "../../preview/fixtures";

const outer = "11111111-1111-4111-8111-111111111111";
const middle = "22222222-2222-4222-8222-222222222222";
const inner = "33333333-3333-4333-8333-333333333333";
const unreadAgent = STORY_AGENTS[0]?.id ?? "a";
const readAgent = STORY_AGENTS[1]?.id ?? "b";

function layout(): SidebarLayoutSnapshot {
  return {
    revision: 1,
    sections: [
      { id: outer, name: "Clients" },
      { id: middle, name: "Acme", parentId: outer },
      { id: inner, name: "Open Bot Code", parentId: middle },
    ],
    order: ["people", outer, middle, inner, "unassigned"],
    agentAssignments: { [unreadAgent]: inner, [readAgent]: outer },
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
      people={[]}
      directThreads={[]}
      activeDirectMemberId={null}
      agentStates={{ [unreadAgent]: { kind: "unread", count: 1 } }}
      agentMoods={{}}
      layout={layout()}
      foldersSupported
      collapsedSectionIds={[]}
      onMutateLayout={async () => undefined}
      onToggleSection={vi.fn()}
      tabIds={["unread"]}
      onTabIdsChange={vi.fn()}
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

const section = (id: string) => document.querySelector<HTMLElement>(`[data-section-id="${id}"]`);

describe("sticky folder headers in a filtered list", () => {
  it("stacks a nested folder header only under the parent headers that are drawn", async () => {
    mount();
    // All tab: every parent header is drawn, so the inner header sticks under two headers.
    expect(section(inner)?.dataset.stickyDepth).toBe("2");
    const unreadTab = await screen.findByRole("tab", { name: /Unread/ });
    fireEvent.pointerDown(unreadTab, { pointerType: "mouse", button: 0 });
    fireEvent.mouseDown(unreadTab, { button: 0 });
    fireEvent.pointerUp(unreadTab, { pointerType: "mouse", button: 0 });
    fireEvent.click(unreadTab);
    await waitFor(() => expect(unreadTab.getAttribute("aria-selected")).toBe("true"));
    // Unread tab: the parent folders have no unread chat and hide their headers. The inner header must not
    // keep a two-header offset, or it sticks on top of the chat row (the overlap bug).
    expect(section(outer)?.querySelector(":scope > header")).toBeNull();
    expect(section(middle)?.querySelector(":scope > header")).toBeNull();
    expect(section(inner)?.querySelector(":scope > header")).not.toBeNull();
    expect(section(inner)?.dataset.stickyDepth).toBe("0");
    expect(section(inner)?.dataset.depth).toBe("2");
  });
});
