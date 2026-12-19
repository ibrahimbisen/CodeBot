import type { SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  type GuestChatPlaces,
  mergeGuestChatLayout,
  mergeGuestChatPins,
  NO_GUEST_CHAT_PLACES,
  planGuestChatLayoutAction,
  planGuestChatPinOrder,
  withGuestChatPin,
  withoutGuestChats,
} from "./guest-chat-places";

const base: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [{ id: "work", name: "Work" }],
  order: ["people", "work", "unassigned"],
  agentAssignments: { a: "work", b: "work" },
  agentOrder: ["a", "b"],
};
const own = ["c", "a", "b"];
const guests = ["guest:1", "guest:2"];
const guestSet = new Set(guests);

function shown(places: GuestChatPlaces, layout = base) {
  return mergeGuestChatLayout(layout, own, guests, places);
}

function inWork(places: GuestChatPlaces, layout = base) {
  const merged = shown(places, layout).layout;
  return merged.agentOrder.filter((id) => merged.agentAssignments[id] === "work");
}

describe("places of invited chats", () => {
  it("puts a new chat at the top of the list", () => {
    expect([...shown(NO_GUEST_CHAT_PLACES).topChatIds]).toEqual(guests);
    const flat = { ...base, sections: [], agentAssignments: {} };
    const merged = shown(NO_GUEST_CHAT_PLACES, flat);
    expect(merged.topChatIds.size).toBe(0);
    expect(merged.layout.agentOrder).toEqual(["guest:1", "guest:2", "a", "b", "c"]);
  });

  it("keeps the exact place in a folder and sends nothing to the host", () => {
    const plan = planGuestChatLayoutAction(
      { type: "move-agent", agentId: "guest:1", sectionId: "work", beforeAgentId: "b" },
      shown(NO_GUEST_CHAT_PLACES),
      guestSet,
      NO_GUEST_CHAT_PLACES,
    );
    expect(plan?.ownAction).toBeNull();
    expect(inWork(plan?.places ?? NO_GUEST_CHAT_PLACES)).toEqual(["a", "guest:1", "b"]);
  });

  it("keeps the order when an own chat goes before or after an invited chat", () => {
    const places: GuestChatPlaces = { chats: { "guest:1": { sectionId: "work", next: ["b"] } }, pins: {} };
    const before = planGuestChatLayoutAction(
      { type: "move-agent", agentId: "c", sectionId: "work", beforeAgentId: "guest:1" },
      shown(places),
      guestSet,
      places,
    );
    expect(before?.ownAction).toEqual({ type: "move-agent", agentId: "c", sectionId: "work", beforeAgentId: "b" });
    const moved = { ...base, agentAssignments: { a: "work", b: "work", c: "work" }, agentOrder: ["a", "c", "b"] };
    expect(inWork(before?.places ?? places, moved)).toEqual(["a", "c", "guest:1", "b"]);
    const after = planGuestChatLayoutAction(
      { type: "move-agent", agentId: "c", sectionId: "work", beforeAgentId: "b" },
      shown(places),
      guestSet,
      places,
    );
    expect(inWork(after?.places ?? places, moved)).toEqual(["a", "guest:1", "c", "b"]);
  });

  it("keeps two invited chats next to each other in order", () => {
    let places = NO_GUEST_CHAT_PLACES;
    for (const [agentId, beforeAgentId] of [
      ["guest:1", "a"],
      ["guest:2", "guest:1"],
    ] as const)
      places =
        planGuestChatLayoutAction(
          { type: "move-agent", agentId, sectionId: "work", beforeAgentId },
          shown(places),
          guestSet,
          places,
        )?.places ?? places;
    expect(inWork(places)).toEqual(["guest:2", "guest:1", "a", "b"]);
    expect(inWork(places, { ...base, agentAssignments: { b: "work" } })).toEqual(["guest:2", "guest:1", "b"]);
  });

  it("never names an invited chat in an action for the host", () => {
    const places: GuestChatPlaces = { chats: { "guest:1": { sectionId: "work", next: [] } }, pins: {} };
    const actions = [
      { type: "move-agent", agentId: "c", sectionId: "work", beforeAgentId: "guest:1" },
      { type: "assign", agentId: "guest:1", sectionId: "work" },
      { type: "create", name: "New", agentId: "guest:1" },
    ] as const;
    for (const action of actions) {
      const plan = planGuestChatLayoutAction(action, shown(places), guestSet, places);
      expect(plan).not.toBeNull();
      expect(JSON.stringify(plan?.ownAction)).not.toContain("guest:");
    }
    expect(
      planGuestChatLayoutAction({ type: "assign", agentId: "c", sectionId: "work" }, shown(places), guestSet, places),
    ).toBeNull();
  });

  it("shows a chat of a deleted folder at the end of the chats without a folder", () => {
    const merged = shown({ chats: { "guest:1": { sectionId: "gone", next: ["a"] } }, pins: {} });
    expect(merged.layout.agentAssignments["guest:1"]).toBeUndefined();
    expect(merged.layout.agentOrder.at(-1)).toBe("guest:1");
    expect([...merged.topChatIds]).toEqual(["guest:2"]);
  });

  it("keeps pins on this computer and in order", () => {
    const ownPins = [
      { kind: "agent", id: "a" },
      { kind: "channel", id: "c" },
    ] as const;
    let places = withGuestChatPin(NO_GUEST_CHAT_PLACES, "guest:1", true);
    expect(mergeGuestChatPins(ownPins, guests, places).map((item) => item.id)).toEqual(["a", "c", "guest:1"]);
    const plan = planGuestChatPinOrder([{ kind: "channel", id: "guest:1" }, ...ownPins], guestSet, places);
    expect(plan.own).toEqual(ownPins);
    places = plan.places;
    expect(mergeGuestChatPins(ownPins, guests, places).map((item) => item.id)).toEqual(["guest:1", "a", "c"]);
    expect(withGuestChatPin(places, "guest:1", false).pins).toEqual({});
  });

  it("forgets a chat that is gone", () => {
    const places: GuestChatPlaces = {
      chats: { "guest:1": { sectionId: null, next: [] }, "guest:2": { sectionId: "work", next: [] } },
      pins: { "guest:1": [] },
    };
    expect(withoutGuestChats(places, new Set(["guest:1"]))).toEqual({
      chats: { "guest:2": { sectionId: "work", next: [] } },
      pins: {},
    });
  });
});
