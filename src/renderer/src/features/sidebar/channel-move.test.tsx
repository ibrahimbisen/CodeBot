// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles: the stubs hold only the members the test reads.
import type { ChannelSummary, SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { STORY_AGENTS, STORY_DIRECT_THREADS, STORY_PRESENCE } from "../../preview/fixtures";

class TestDragEvent extends MouseEvent {
  dataTransfer: unknown;
  constructor(type: string, init: MouseEventInit & { dataTransfer?: unknown } = {}) {
    super(type, init);
    this.dataTransfer = init.dataTransfer;
  }
}
Object.defineProperty(globalThis, "DragEvent", { value: TestDragEvent, configurable: true });

const folderId = "11111111-1111-4111-8111-111111111111";
const channelId = "4b60f102-f69f-41da-9dc0-7754508c2b20";

const channel = {
  id: channelId,
  name: "Hexis Group Chat Gang",
  title: "",
  archived: false,
  revision: 1,
  createdAt: "2026-12-18T10:00:00.000Z",
  members: [],
  unreadCount: 0,
  activeTasks: 0,
  lastMessage: null,
} as unknown as ChannelSummary;

const inFolder = STORY_AGENTS[0]?.id ?? "a";

function layout(): SidebarLayoutSnapshot {
  return {
    revision: 1,
    sections: [{ id: folderId, name: "Core team" }],
    order: ["people", "unassigned", folderId],
    agentAssignments: { [inFolder]: folderId },
    agentOrder: [],
  };
}

async function choose(text: string) {
  const items = await screen.findAllByRole("menuitem", { name: text });
  const item = items[items.length - 1];
  if (!item) throw new Error("no item");
  fireEvent.keyDown(item, { key: "Enter" });
}

function mount(onMutateLayout: (action: unknown) => Promise<void>) {
  return render(() => (
    <Sidebar
      serverName="Local"
      onOpenServerSettings={vi.fn()}
      agents={STORY_AGENTS}
      channels={[channel]}
      activeAgentId=""
      people={STORY_PRESENCE.members}
      directThreads={STORY_DIRECT_THREADS}
      activeDirectMemberId={null}
      agentStates={{}}
      agentMoods={{}}
      layout={layout()}
      foldersSupported
      collapsedSectionIds={[]}
      onMutateLayout={onMutateLayout as never}
      onToggleSection={vi.fn()}
      pinnedItems={[]}
      peopleOrder={[]}
      onPin={vi.fn()}
      onUnpin={vi.fn()}
      onReorderPinned={vi.fn()}
      onReorderPeople={vi.fn()}
      onSelectAgent={vi.fn()}
      onSelectChannel={vi.fn()}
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

describe("move a group chat", () => {
  it("control: moves an agent into a folder from its menu", async () => {
    const mutate = vi.fn(async () => undefined);
    mount(mutate);
    const agent = STORY_AGENTS[0];
    if (!agent) throw new Error("no agent");
    const row = (await screen.findAllByText(agent.name))[0]?.closest("button");
    if (!row) throw new Error("no row");
    fireEvent.contextMenu(row, { clientX: 10, clientY: 10 });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Move to" }), { key: "ArrowRight" });
    await choose("Core team");
    await waitFor(() =>
      expect(mutate).toHaveBeenCalledWith({ type: "assign", agentId: agent.id, sectionId: folderId }),
    );
  });

  it("moves a group chat into a folder from its menu", async () => {
    const mutate = vi.fn(async () => undefined);
    mount(mutate);
    const row = (await screen.findByText("Hexis Group Chat Gang")).closest("button");
    if (!row) throw new Error("no row");
    fireEvent.contextMenu(row, { clientX: 10, clientY: 10 });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Move to" }), { key: "ArrowRight" });
    await choose("Core team");
    await waitFor(() =>
      expect(mutate).toHaveBeenCalledWith({ type: "assign", agentId: channelId, sectionId: folderId }),
    );
  });

  it("drags a group chat into a folder", async () => {
    const mutate = vi.fn(async () => undefined);
    const view = mount(mutate);
    const nav = view.container.querySelector<HTMLElement>("nav.agent-list");
    if (!nav) throw new Error("no list");
    const rect = (top: number, bottom: number) =>
      ({
        top,
        bottom,
        left: 0,
        right: 300,
        width: 300,
        height: bottom - top,
        x: 0,
        y: top,
        toJSON: () => ({}),
      }) as DOMRect;
    nav.getBoundingClientRect = () => rect(0, 2000);
    const all = [...nav.querySelectorAll<HTMLElement>("[data-section-id]")];
    let y = 0;
    for (const section of all) {
      const rows = [...section.querySelectorAll<HTMLElement>("[data-chat-id]")];
      const top = y;
      for (const row of rows) {
        const rowTop = y;
        row.getBoundingClientRect = () => rect(rowTop, rowTop + 50);
        y += 50;
      }
      y += 40;
      section.getBoundingClientRect = () => rect(top, y);
    }
    const folder = nav.querySelector<HTMLElement>(`[data-section-id="${folderId}"]`);
    const row = nav.querySelector<HTMLElement>(`[data-chat-id="${channelId}"]`);
    if (!folder || !row) throw new Error("no folder or row");
    const dataTransfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
    fireEvent.dragStart(row, { dataTransfer, clientX: 10, clientY: 10 });
    const point = { clientX: 100, clientY: folder.getBoundingClientRect().top + 20, dataTransfer };
    fireEvent.dragOver(nav, point);
    fireEvent.drop(nav, point);
    expect(mutate).toHaveBeenCalledWith({
      type: "move-agent",
      agentId: channelId,
      sectionId: folderId,
      beforeAgentId: inFolder,
    });
  });

  it("shows the line where the chat will land", async () => {
    const view = mount(vi.fn(async () => undefined));
    const nav = view.container.querySelector<HTMLElement>("nav.agent-list");
    if (!nav) throw new Error("no list");
    const rect = (top: number, bottom: number) =>
      ({
        top,
        bottom,
        left: 0,
        right: 300,
        width: 300,
        height: bottom - top,
        x: 0,
        y: top,
        toJSON: () => ({}),
      }) as DOMRect;
    nav.getBoundingClientRect = () => rect(0, 2000);
    let y = 0;
    for (const section of nav.querySelectorAll<HTMLElement>("[data-section-id]")) {
      const top = y;
      for (const row of section.querySelectorAll<HTMLElement>("[data-chat-id]")) {
        const rowTop = y;
        row.getBoundingClientRect = () => rect(rowTop, rowTop + 50);
        y += 50;
      }
      y += 40;
      section.getBoundingClientRect = () => rect(top, y);
    }
    const target = nav.querySelector<HTMLElement>(`[data-chat-id="${inFolder}"]`);
    const row = nav.querySelector<HTMLElement>(`[data-chat-id="${channelId}"]`);
    if (!target || !row) throw new Error("no rows");
    const dataTransfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
    fireEvent.dragStart(row, { dataTransfer, clientX: 10, clientY: 10 });
    const top = target.getBoundingClientRect().top;
    const point = { clientX: 100, clientY: top + 40, dataTransfer };
    fireEvent.dragOver(nav, point);
    await waitFor(() => expect(target.classList.contains("sidebar-drop-line-after")).toBe(true));
    expect(target.classList.contains("sidebar-drop-line-before")).toBe(false);
    fireEvent.drop(nav, point);
    await waitFor(() => expect(target.classList.contains("sidebar-drop-line-after")).toBe(false));
  });
});
