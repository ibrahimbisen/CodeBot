// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles: the stubs hold only the members the test reads.
import type { ChannelSummary, SidebarLayoutAction, SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import { fireEvent, render } from "@solidjs/testing-library";
import { createMemo, createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { STORY_AGENTS, STORY_DIRECT_THREADS, STORY_PRESENCE } from "../../preview/fixtures";
import { mergeChatPlacements, withChatPlacement } from "./chat-project-placement";
import { planProjectDrop } from "./project-chat-drop";
import { mergeProjectFolders, type ProjectFolderPlacements } from "./project-folder-placement";

class TestDragEvent extends MouseEvent {
  dataTransfer: unknown;
  constructor(type: string, init: MouseEventInit & { dataTransfer?: unknown } = {}) {
    super(type, init);
    this.dataTransfer = init.dataTransfer;
  }
}
Object.defineProperty(globalThis, "DragEvent", { value: TestDragEvent, configurable: true });

const first = STORY_AGENTS[0];
if (!first) throw new Error("no story agent");
const AGENTS = [...STORY_AGENTS, { ...first, id: "extra-agent", name: "Extra agent" }];
const [a1, a2, a3, a4] = AGENTS.map((agent) => agent.id) as [string, string, string, string];
const group = "group-chat-1";
const hexis = "project:hexis";
const personal = "project:personal";

const channel = {
  id: group,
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

interface State {
  projects: { id: string; name: string; agentIds: string[] }[];
  placements: ProjectFolderPlacements;
  hostAssignments: Record<string, string>;
  hostOrder: string[];
}

function initial(): State {
  return {
    projects: [
      { id: "hexis", name: "Hexis", agentIds: [a1, a2] },
      { id: "personal", name: "Personal", agentIds: [a3] },
    ],
    placements: {},
    hostAssignments: {},
    hostOrder: [a1, a2, a3, a4, group],
  };
}

function displayed(state: State): SidebarLayoutSnapshot {
  const base: SidebarLayoutSnapshot = {
    revision: 1,
    sections: [],
    order: ["people", "unassigned"],
    agentAssignments: { ...state.hostAssignments },
    agentOrder: state.hostOrder,
  };
  const assignments = { ...base.agentAssignments };
  for (const project of state.projects) for (const id of project.agentIds) assignments[id] = `project:${project.id}`;
  const folders = state.projects.map((project) => ({
    projectId: project.id,
    sectionId: `project:${project.id}`,
    name: project.name,
  }));
  return mergeChatPlacements(
    { ...base, ...mergeProjectFolders(base, folders, state.placements), agentAssignments: assignments },
    new Set(state.projects.map((project) => `project:${project.id}`)),
    new Set([group]),
    state.placements,
  );
}

function applyAction(state: State, action: SidebarLayoutAction): void {
  const drop = planProjectDrop(action, {
    projects: state.projects,
    agentIds: new Set(AGENTS.map((agent) => agent.id)),
    channelIds: new Set([group]),
    canAddAgents: true,
  });
  if (!drop || drop.kind !== "place") throw new Error(`no place for ${JSON.stringify(action)}`);
  if (drop.addToProjectId) {
    for (const project of state.projects) project.agentIds = project.agentIds.filter((id) => id !== drop.chatId);
    state.projects.find((project) => project.id === drop.addToProjectId)?.agentIds.push(drop.chatId);
  }
  state.placements = withChatPlacement(state.placements, drop.chatId, drop.place);
}

const rect = (top: number, bottom: number) =>
  ({ top, bottom, left: 0, right: 300, width: 300, height: bottom - top, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;

function mount(state: State, onAction: (action: SidebarLayoutAction) => void) {
  const [current, setCurrent] = createSignal(state);
  const layout = createMemo(() => displayed(current()));
  const view = render(() => (
    <Sidebar
      serverName="Local"
      onOpenServerSettings={vi.fn()}
      agents={AGENTS}
      channels={[channel]}
      activeAgentId=""
      people={STORY_PRESENCE.members}
      directThreads={STORY_DIRECT_THREADS}
      activeDirectMemberId={null}
      agentStates={{}}
      agentMoods={{}}
      layout={layout()}
      foldersSupported
      lockedSectionIds={new Set([hexis, personal])}
      collapsedSectionIds={[]}
      onMutateLayout={async (action) => {
        onAction(action);
        setCurrent({ ...state });
      }}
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
  const nav = view.container.querySelector<HTMLElement>("nav.agent-list");
  if (!nav) throw new Error("no list");
  return { view, nav };
}

function measure(nav: HTMLElement): void {
  nav.getBoundingClientRect = () => rect(0, 4000);
  let y = 0;
  for (const section of nav.querySelectorAll<HTMLElement>("[data-section-id]")) {
    const top = y;
    for (const row of section.querySelectorAll<HTMLElement>("[data-chat-id]")) {
      const rowTop = y;
      row.getBoundingClientRect = () => rect(rowTop, rowTop + 50);
      y += 50;
    }
    y += 40;
    const bottom = y;
    section.getBoundingClientRect = () => rect(top, bottom);
  }
}

function listing(nav: HTMLElement): Record<string, string[]> {
  const result: Record<string, string[]> = {};
  for (const section of nav.querySelectorAll<HTMLElement>("[data-section-id]")) {
    const id = section.dataset.sectionId ?? "";
    result[id] = [...section.querySelectorAll<HTMLElement>(":scope > .sidebar-section-collapse [data-chat-id]")].map(
      (row) => row.dataset.chatId ?? "",
    );
  }
  return result;
}

async function drag(
  nav: HTMLElement,
  chatId: string,
  targetChatId: string | null,
  sectionId: string,
  where: "upper" | "lower",
) {
  measure(nav);
  const row = nav.querySelector<HTMLElement>(`[data-chat-id="${chatId}"]`);
  if (!row) throw new Error(`no row ${chatId}`);
  const dataTransfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
  fireEvent.dragStart(row, { dataTransfer, clientX: 10, clientY: 10 });
  let clientY: number;
  const targetRow = targetChatId ? nav.querySelector<HTMLElement>(`[data-chat-id="${targetChatId}"]`) : null;
  if (targetRow) {
    const box = targetRow.getBoundingClientRect();
    clientY = where === "upper" ? box.top + 10 : box.bottom - 10;
  } else {
    const section = nav.querySelector<HTMLElement>(`[data-section-id="${sectionId}"]`);
    clientY = (section?.getBoundingClientRect().bottom ?? 0) - 5;
  }
  const point = { clientX: 100, clientY, dataTransfer };
  fireEvent.dragOver(nav, point);
  fireEvent.drop(nav, point);
  await new Promise((resolve) => setTimeout(resolve, 20));
}

describe("drag a chat into a project, end to end", () => {
  it("puts a group chat between two agents, then an agent between projects, then out, and survives a reload", async () => {
    const state = initial();
    const actions: SidebarLayoutAction[] = [];
    const { nav } = mount(state, (action) => {
      actions.push(action);
      applyAction(state, action);
    });
    expect(listing(nav)[hexis]).toEqual([a1, a2]);

    await drag(nav, group, a2, hexis, "upper");
    expect(listing(nav)[hexis]).toEqual([a1, group, a2]);
    expect(state.projects[0]?.agentIds).toEqual([a1, a2]);

    await drag(nav, a3, a1, hexis, "upper");
    expect(listing(nav)[hexis]).toEqual([a3, a1, group, a2]);
    expect(listing(nav)[personal]).toEqual([]);
    expect(state.projects[1]?.agentIds).toEqual([]);

    await drag(nav, a1, group, hexis, "lower");
    expect(listing(nav)[hexis]).toEqual([a3, group, a1, a2]);

    await drag(nav, group, null, hexis, "lower");
    expect(listing(nav)[hexis]).toEqual([a3, a1, a2, group]);

    const saved = JSON.parse(JSON.stringify(state)) as State;
    const reloaded = mount(saved, () => undefined);
    expect(listing(reloaded.nav)[hexis]).toEqual([a3, a1, a2, group]);
    expect(new Set(saved.projects[0]?.agentIds)).toEqual(new Set([a1, a2, a3]));
    expect(Object.keys(saved.placements).every((key) => key.startsWith("chat:"))).toBe(true);
  });

  it("takes a group chat out of a project and back to Unassigned", async () => {
    const state = initial();
    state.placements = withChatPlacement({}, group, { projectSectionId: hexis, beforeChatId: null });
    const { nav } = mount(state, (action) => {
      if (action.type === "move-agent" || action.type === "assign") {
        state.placements = withChatPlacement(state.placements, action.agentId, null);
        state.hostAssignments = {};
      }
    });
    expect(listing(nav)[hexis]).toContain(group);
    await drag(nav, group, a4, "unassigned", "upper");
    expect(listing(nav)[hexis]).not.toContain(group);
    expect(listing(nav).unassigned).toContain(group);
    expect(state.placements).toEqual({});
  });

  it("changes nothing when a chat is dropped at its own place", async () => {
    const state = initial();
    const actions: SidebarLayoutAction[] = [];
    const { nav } = mount(state, (action) => actions.push(action));
    await drag(nav, a2, a2, hexis, "upper");
    await drag(nav, a2, null, hexis, "lower");
    expect(actions).toEqual([]);
  });
});
