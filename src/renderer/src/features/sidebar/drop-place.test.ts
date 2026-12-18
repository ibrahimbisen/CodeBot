// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles: the stubs hold only the members the test reads.
import {
  type ChatDragSlot,
  type SectionDragSlot,
  type SidebarDragWorld,
  sidebarDropTargetAt,
} from "@codebot/ui/features/sidebar/sidebar-drag-model";
import { describe, expect, it } from "vitest";

const rect = (top: number, bottom: number) => ({ top, bottom, left: 0, right: 300 }) as DOMRect;

function chat(chatId: string, sectionId: string, top: number): ChatDragSlot {
  return { chatId, sectionId, top, bottom: top + 50, centerY: top + 25, height: 50, element: {} as HTMLElement };
}
function section(sectionId: string, top: number, bottom: number): SectionDragSlot {
  return { sectionId, top, bottom, centerY: (top + bottom) / 2, header: { height: 30, stickTop: null } };
}

function world(source: string, over: Partial<SidebarDragWorld> = {}): SidebarDragWorld {
  const chats = [chat("a", "unassigned", 0), chat("b", "unassigned", 50), chat("c", "f", 200), chat("d", "f", 250)];
  return {
    chatScrollDelta: 0,
    chatSlots: new Map(chats.map((slot) => [slot.chatId, slot])),
    canPinDraggedItem: () => false,
    chatsSorted: false,
    geometry: { list: rect(0, 1000), pinned: null },
    personSlots: new Map(),
    pinnedSlots: [],
    sectionAcceptsChat: () => true,
    sectionScrollDelta: 0,
    sectionSlots: new Map([
      ["unassigned", section("unassigned", 0, 110)],
      ["f", section("f", 170, 310)],
      ["empty", section("empty", 330, 360)],
      ["project", section("project", 380, 440)],
    ]),
    folders: null,
    session: { source: { kind: "chat", id: source, origin: "section" }, startScrollTop: 0 },
    sessionScrollDelta: 0,
    ...over,
  };
}
const at = (clientY: number) => ({ clientX: 100, clientY });

describe("the place where a dragged chat lands", () => {
  it("lands before a row in the upper half and after it in the lower half", () => {
    expect(sidebarDropTargetAt(world("a"), at(210))).toEqual({
      kind: "chat",
      target: { chatId: "c", placement: "before", sectionId: "f" },
    });
    expect(sidebarDropTargetAt(world("a"), at(290))).toEqual({
      kind: "chat",
      target: { chatId: "d", placement: "after", sectionId: "f" },
    });
  });
  it("lands first when the pointer is on the folder header", () => {
    expect(sidebarDropTargetAt(world("a"), at(180))).toEqual({
      kind: "chat",
      target: { chatId: "c", placement: "before", sectionId: "f" },
    });
  });
  it("lands last below the last row, and in an empty folder", () => {
    expect(sidebarDropTargetAt(world("a"), at(305))).toEqual({ kind: "section", sectionId: "f" });
    expect(sidebarDropTargetAt(world("a"), at(350))).toEqual({ kind: "section", sectionId: "empty" });
  });
  it("changes nothing when a chat is dropped at its own place in the same folder", () => {
    expect(sidebarDropTargetAt(world("d"), at(305))).toBeNull();
    expect(sidebarDropTargetAt(world("d"), at(260))).toBeNull();
    expect(sidebarDropTargetAt(world("b"), at(105))).toBeNull();
    expect(sidebarDropTargetAt(world("c"), at(305))).toEqual({ kind: "section", sectionId: "f" });
    expect(sidebarDropTargetAt(world("a"), at(2))).toBeNull();
  });
  it("lands first above the first row of a folder", () => {
    expect(sidebarDropTargetAt(world("a"), at(172))).toEqual({
      kind: "chat",
      target: { chatId: "c", placement: "before", sectionId: "f" },
    });
  });
  it("does not move a chat that is dropped on its own row", () => {
    expect(sidebarDropTargetAt(world("c"), at(220))).toBeNull();
  });
  it("lets a group chat and an agent land in a project", () => {
    expect(sidebarDropTargetAt(world("chan"), at(400))).toEqual({ kind: "section", sectionId: "project" });
    expect(sidebarDropTargetAt(world("a"), at(400))).toEqual({ kind: "section", sectionId: "project" });
  });
  it("drops on the folder only when the list is sorted by time", () => {
    expect(sidebarDropTargetAt(world("a", { chatsSorted: true }), at(210))).toEqual({
      kind: "section",
      sectionId: "f",
    });
    expect(sidebarDropTargetAt(world("a", { chatsSorted: true }), at(20))).toBeNull();
  });
});
