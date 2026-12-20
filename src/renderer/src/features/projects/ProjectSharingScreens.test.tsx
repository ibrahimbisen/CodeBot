import type {
  ProjectShareChat,
  ProjectShareChatsPage,
  ProjectSharing,
  ProjectSummary,
  SetProjectSharingInput,
  TeamMemberSummary,
} from "@codebot/contracts/ipc";
import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createEffect, flush, onSettled } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { ProjectSharingTab, SharingDialogs } from "./ProjectSharingTab";
import { createProjectSharing } from "./project-sharing-controller";

function click(element: Element): void {
  fireEvent.click(element);
  flush();
}

function change(element: Element, init: { target: { value: string } }): void {
  fireEvent.change(element, init);
  flush();
}

function input(element: Element, init: { target: { value: string } }): void {
  fireEvent.input(element, init);
  flush();
}

function key(element: Element, init: { key: string }): void {
  fireEvent.keyDown(element, init);
  flush();
}

const PROJECT: ProjectSummary = {
  id: "p1",
  name: "Web shop",
  color: null,
  mainFolder: "/work",
  additionalFolders: [],
  accessLevel: "strict",
  defaultRuntime: null,
  replyRule: null,
  instructions: "",
  agentIds: ["a1"],
  ownerId: "owner",
  createdAt: "",
  updatedAt: "",
  archivedAt: null,
};

function member(id: string, name: string, role: TeamMemberSummary["role"] = "member"): TeamMemberSummary {
  return {
    id,
    username: name.toLowerCase().replaceAll(" ", ""),
    email: null,
    name,
    role,
    createdAt: "",
    disabled: false,
  };
}

const MEMBERS = [
  member("ben", "Ben Carter"),
  member("anna", "Anna Lee"),
  member("cy", "Cy Ng"),
  member("boss", "Olga Petrova", "admin"),
];

function stored(overrides: Partial<ProjectSharing> = {}): ProjectSharing {
  return {
    projectId: "p1",
    revision: 4,
    everyone: null,
    members: [{ memberId: "ben", level: "view", chats: { all: false, main: ["a1"], tasks: ["t1", "t2"] } }],
    started: [],
    trustedFullAccess: false,
    exposure: {
      folderLock: "strict",
      unlockedAgents: 0,
      autoApproveAgents: 0,
      needsTrust: false,
      remoteScreenAllMembers: false,
      otherAccess: [],
    },
    ...overrides,
  };
}

const CHATS: ProjectShareChat[] = [
  { agentId: "a1", taskId: null, title: "Main chat", updatedAt: null, archived: false, origin: "main", startedBy: [] },
  {
    agentId: "a1",
    taskId: "t1",
    title: "Fix login bug",
    updatedAt: "2026-12-15T10:00:00Z",
    archived: false,
    origin: "user",
    startedBy: [],
  },
  {
    agentId: "a1",
    taskId: "t2",
    title: "Tax notes",
    updatedAt: "2026-12-14T10:00:00Z",
    archived: false,
    origin: "user",
    startedBy: [],
  },
  {
    agentId: "a1",
    taskId: "t3",
    title: "Deploy plan",
    updatedAt: "2026-12-13T10:00:00Z",
    archived: false,
    origin: "user",
    startedBy: [],
  },
];

interface Setup {
  sharing?: ProjectSharing | (() => Promise<ProjectSharing>);
  members?: () => Promise<TeamMemberSummary[]>;
  online?: boolean;
  listShareChats?: () => Promise<ProjectShareChatsPage>;
}

function mount(setup: Setup = {}) {
  const saved: SetProjectSharingInput[] = [];
  const getSharing = vi.fn(async () => {
    const value = setup.sharing ?? stored();
    return typeof value === "function" ? value() : value;
  });
  const setSharing = vi.fn(async (input: SetProjectSharingInput): Promise<ProjectSharing> => {
    saved.push(input);
    return stored({ revision: input.revision + 1, everyone: input.everyone, members: input.members });
  });
  const listShareChats = vi.fn(
    setup.listShareChats ?? (async () => ({ chats: CHATS, nextCursor: null, total: CHATS.length })),
  );
  function Harness() {
    const controller = createProjectSharing({
      projectId: "p1",
      port: { getSharing, setSharing, onSharingChanged: () => () => undefined },
      loadMembers: setup.members ?? (async () => MEMBERS),
      messageOf: (cause) => (cause instanceof Error ? cause.message : String(cause)),
    });
    let stop: (() => void) | undefined;
    createEffect(
      () => true,
      () => {
        stop = controller.start();
      },
    );
    onSettled(() => () => stop?.());
    return (
      <>
        <ProjectSharingTab
          project={PROJECT}
          controller={controller}
          online={setup.online ?? true}
          agentNames={new Map([["a1", "Ada"]])}
          listShareChats={listShareChats}
          onOpenFolderLock={() => undefined}
        />
        <SharingDialogs controller={controller} onOpenFolderLock={() => undefined} />
      </>
    );
  }
  render(() => <Harness />);
  return { saved, getSharing, setSharing, listShareChats };
}

describe("the people tab", () => {
  it("shows the owner, the Everyone row and each person with the level and the chats", async () => {
    mount();
    expect(await screen.findByText("Ben Carter")).toBeTruthy();
    expect(screen.getByText("Everyone on this server")).toBeTruthy();
    expect(screen.getByText("3 chats")).toBeTruthy();
    expect(screen.getByText("Admins of this server always have full access.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Remove Ben Carter" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add people" })).toBeEnabled();
  });

  it("names the row for a screen reader with the name, the level and the chats", async () => {
    mount();
    await screen.findByText("Ben Carter");
    expect(document.querySelector('[aria-label="Ben Carter, Can view, 3 chats"]')).not.toBeNull();
  });

  it("shows a loading state first and keeps Add people and Save off", async () => {
    mount({ sharing: () => new Promise(() => undefined) });
    expect(await screen.findByRole("status")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add people" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  });

  it("shows a read error with a Retry button and no rows", async () => {
    const { getSharing } = mount({
      sharing: () => Promise.reject(new Error("down")),
    });
    expect(await screen.findByText("Could not load the sharing list.")).toBeTruthy();
    expect(screen.queryByText("Ben Carter")).toBeNull();
    click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(getSharing).toHaveBeenCalledTimes(2));
  });

  it("shows the empty line when nothing is shared", async () => {
    mount({ sharing: stored({ members: [] }) });
    expect(await screen.findByText("This project is not shared with anybody.")).toBeTruthy();
  });

  it("turns everything off while the server is offline", async () => {
    mount({ online: false });
    await screen.findByText("Ben Carter");
    expect(screen.getByText("No connection to the server. You can look, but not save.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add people" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Remove Ben Carter" })).toBeDisabled();
  });

  it("saves a level change with the revision that was read", async () => {
    const { saved } = mount();
    await screen.findByText("Ben Carter");
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    const selects = screen.getAllByRole("combobox");
    const ben = selects[selects.length - 1];
    if (!ben) throw new Error("No level select");
    change(ben, { target: { value: "chat" } });
    expect(save).toBeEnabled();
    click(save);
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]?.revision).toBe(4);
    expect(saved[0]?.members[0]).toMatchObject({ memberId: "ben", level: "chat" });
  });

  it("puts the controls of a row in the keyboard order: level, Change chats, Remove", async () => {
    mount();
    await screen.findByText("Ben Carter");
    const levels = screen.getAllByRole("combobox");
    const level = levels[levels.length - 1];
    if (!level) throw new Error("No level select");
    const change = screen.getByRole("button", { name: "Change chats" });
    const remove = screen.getByRole("button", { name: "Remove Ben Carter" });
    for (const control of [level, change, remove]) expect(control.tabIndex).toBe(0);
    expect(level.compareDocumentPosition(change) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(change.compareDocumentPosition(remove) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    change.focus();
    expect(change).toHaveFocus();
  });
});

describe("the add people screen", () => {
  async function open() {
    const view = mount();
    await screen.findByText("Ben Carter");
    click(screen.getByRole("button", { name: "Add people" }));
    return view;
  }

  it("lists members that have no row, and no admins", async () => {
    await open();
    expect(await screen.findByText("Anna Lee")).toBeTruthy();
    expect(screen.getByText("Cy Ng")).toBeTruthy();
    expect(screen.queryByRole("checkbox", { name: /Ben Carter/ })).toBeNull();
    expect(screen.queryByText("Olga Petrova")).toBeNull();
    expect(screen.getByText("Owners and admins are not listed. They already have access.")).toBeTruthy();
  });

  it("filters by name and says when no member matches", async () => {
    await open();
    await screen.findByText("Anna Lee");
    const search = screen.getByRole("searchbox", { name: "Search members" });
    input(search, { target: { value: "cy" } });
    expect(screen.queryByText("Anna Lee")).toBeNull();
    expect(screen.getByText("Cy Ng")).toBeTruthy();
    input(search, { target: { value: "zzz" } });
    expect(screen.getByText("No member with that name.")).toBeTruthy();
  });

  it("moves with the arrow keys, ticks, and goes on with Enter to the chat page", async () => {
    await open();
    await screen.findByText("Anna Lee");
    const list = screen.getByRole("list", { name: "Add people" });
    const boxes = within(list).getAllByRole("checkbox");
    expect(boxes).toHaveLength(2);
    const [first, second] = boxes;
    if (!first || !second) throw new Error("Two boxes expected");
    first.focus();
    key(first, { key: "ArrowDown" });
    expect(second).toHaveFocus();
    key(second, { key: "ArrowUp" });
    expect(first).toHaveFocus();
    key(first, { key: "End" });
    expect(second).toHaveFocus();
    key(second, { key: "Home" });
    expect(first).toHaveFocus();
    expect(first).not.toBeChecked();
    click(first);
    expect(first).toBeChecked();
    key(first, { key: "Enter" });
    expect(await screen.findByRole("tree")).toBeTruthy();
  });

  it("does not go on with Enter while nobody is ticked", async () => {
    await open();
    await screen.findByText("Anna Lee");
    const [first] = within(screen.getByRole("list", { name: "Add people" })).getAllByRole("checkbox");
    if (!first) throw new Error("A box is expected");
    key(first, { key: "Enter" });
    expect(screen.queryByRole("tree")).toBeNull();
  });

  it("shows an error with a retry when the members do not load", async () => {
    mount({ members: () => Promise.reject(new Error("no")) });
    await screen.findByText("ben");
    click(screen.getByRole("button", { name: "Add people" }));
    expect(await screen.findByText("Could not load the members.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
  });
});

describe("the choose chats screen", () => {
  async function open() {
    const view = mount();
    await screen.findByText("Ben Carter");
    click(screen.getByRole("button", { name: "Change chats" }));
    await screen.findByRole("tree");
    return view;
  }

  it("shows the count, the chats and the notice that cannot be closed", async () => {
    await open();
    expect(screen.getByText("3 of 4 selected")).toBeTruthy();
    expect(screen.getByRole("treeitem", { name: /Fix login bug/ })).toBeTruthy();
    expect(screen.getByText("What picking chats does not hide")).toBeTruthy();
    expect(screen.getByText(/The agent remembers things from all its chats/)).toBeTruthy();
  });

  it("moves with the arrow keys, ticks with Space and jumps with Home and End", async () => {
    await open();
    const tree = screen.getByRole("tree");
    key(tree, { key: "Home" });
    key(tree, { key: "ArrowDown" });
    const first = tree.getAttribute("aria-activedescendant");
    expect(first).toBeTruthy();
    key(tree, { key: "End" });
    expect(tree.getAttribute("aria-activedescendant")).not.toBe(first);
    const last = screen.getByRole("treeitem", { name: /Deploy plan/ });
    expect(last.getAttribute("aria-selected")).toBe("false");
    key(tree, { key: " " });
    expect(screen.getByRole("treeitem", { name: /Deploy plan/ }).getAttribute("aria-selected")).toBe("true");
    expect(screen.getByText("4 of 4 selected")).toBeTruthy();
    key(tree, { key: " " });
    expect(screen.getByText("3 of 4 selected")).toBeTruthy();
  });

  it("folds and opens an agent group with Left and Right", async () => {
    await open();
    const tree = screen.getByRole("tree");
    key(tree, { key: "Home" });
    const group = tree.querySelector('[aria-level="1"]');
    expect(group?.getAttribute("aria-expanded")).toBe("true");
    key(tree, { key: "ArrowLeft" });
    expect(tree.querySelector('[aria-level="1"]')?.getAttribute("aria-expanded")).toBe("false");
    key(tree, { key: "ArrowRight" });
    expect(tree.querySelector('[aria-level="1"]')?.getAttribute("aria-expanded")).toBe("true");
  });

  it("filters the rows by title without changing the ticks", async () => {
    await open();
    input(screen.getByRole("searchbox", { name: "Search chats" }), { target: { value: "deploy" } });
    expect(screen.queryByRole("treeitem", { name: /Fix login bug/ })).toBeNull();
    expect(screen.getByRole("treeitem", { name: /Deploy plan/ })).toBeTruthy();
    expect(screen.getByText("3 of 4 selected")).toBeTruthy();
  });

  it("clears the ticks with Clear and goes back with Back", async () => {
    await open();
    click(screen.getByRole("button", { name: "Clear" }));
    expect(screen.getByText("0 of 4 selected")).toBeTruthy();
    click(screen.getByRole("button", { name: "Back" }));
    expect(await screen.findByText("Ben Carter")).toBeTruthy();
  });

  it("shows a read error with Retry and keeps the ticks", async () => {
    let calls = 0;
    mount({
      listShareChats: async () => {
        calls += 1;
        if (calls === 1) throw new Error("no");
        return { chats: CHATS, nextCursor: null, total: CHATS.length };
      },
    });
    await screen.findByText("Ben Carter");
    click(screen.getByRole("button", { name: "Change chats" }));
    expect(await screen.findByText("Could not load the chats.")).toBeTruthy();
    click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("tree")).toBeTruthy();
  });
});

describe("the search of the chat list and the buttons that tick many chats", () => {
  async function openAndSearch() {
    const mounted = mount({
      sharing: stored({ members: [{ memberId: "anna", level: "view", chats: { all: false, main: [], tasks: [] } }] }),
    });
    await screen.findByText("Anna Lee");
    click(screen.getByRole("button", { name: "Change chats" }));
    await screen.findByText("Tax notes");
    input(screen.getByRole("searchbox", { name: "Search chats" }), { target: { value: "login" } });
    await waitFor(() => expect(screen.queryByText("Tax notes")).toBeNull());
    return mounted;
  }

  it("Select all ticks only the chats that the search shows", async () => {
    const { saved } = await openAndSearch();
    click(screen.getByRole("button", { name: "Select all" }));
    await waitFor(() => expect(screen.queryByText("0 of 4 selected")).toBeNull());
    click(screen.getByRole("button", { name: "Done" }));
    click(await screen.findByRole("button", { name: "Save" }));
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]?.members[0]?.chats).toEqual({ all: false, main: [], tasks: ["t1"] });
  });

  it("All of an agent ticks only the chats that the search shows", async () => {
    const { saved } = await openAndSearch();
    click(screen.getByRole("button", { name: "All of Ada" }));
    click(screen.getByRole("button", { name: "Done" }));
    click(await screen.findByRole("button", { name: "Save" }));
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]?.members[0]?.chats).toEqual({ all: false, main: [], tasks: ["t1"] });
  });
});
