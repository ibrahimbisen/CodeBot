import type { IncomingChatInvitation } from "@codebot/contracts/chat-invitations";
import { describe, expect, it, vi } from "vitest";
import { toSidebarInvitations } from "./InvitationCards";
import { createInvitationsStore, INVITATION_SEEN_DELAY_MS } from "./invitations-store";

function invitation(id: string, createdAt: number, name: string | null = "Host One"): IncomingChatInvitation {
  return {
    inviteId: id,
    hostId: `host-${id}`,
    chatName: `Chat ${id}`,
    from: { userId: `user-${id}`, name, avatarUrl: null },
    createdAt,
    expiresAt: createdAt + 1_000_000,
  };
}

function setup(initial: IncomingChatInvitation[]) {
  let current = initial;
  const byHandle = new Map<ReturnType<typeof setTimeout>, { run: () => void; ms: number; live: boolean }>();
  const timers: { run: () => void; ms: number; live: boolean }[] = [];
  const port = {
    list: vi.fn(async () => ({ supported: true, invitations: current })),
    seen: vi.fn(async () => undefined),
    accept: vi.fn(async ({ inviteId }: { inviteId: string }) => ({ serverId: `server-${inviteId}` })),
    decline: vi.fn(async () => undefined),
  };
  const openChat = vi.fn();
  const store = createInvitationsStore({
    port,
    openChat,
    errorText: (_error, kind) => `failed ${kind}`,
    setTimer: (run, ms) => {
      const timer = { run, ms, live: true };
      timers.push(timer);
      const handle = setTimeout(() => undefined, 0);
      clearTimeout(handle);
      byHandle.set(handle, timer);
      return handle;
    },
    clearTimer: (handle) => {
      const timer = byHandle.get(handle);
      if (timer) timer.live = false;
    },
  });
  return {
    store,
    port,
    openChat,
    timers,
    setList: (next: IncomingChatInvitation[]) => {
      current = next;
    },
  };
}

describe("invitations store", () => {
  it("lists the newest first", async () => {
    const { store } = setup([invitation("a", 1), invitation("b", 3), invitation("c", 2)]);
    await store.refresh();
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["b", "c", "a"]);
  });

  it("accepts, opens the chat and keeps the other invitations", async () => {
    const { store, port, openChat } = setup([invitation("a", 2), invitation("b", 1)]);
    await store.refresh();
    const done = store.accept("a");
    expect(store.snapshot().pending.a).toBe("accept");
    await done;
    expect(port.accept).toHaveBeenCalledWith({ inviteId: "a" });
    expect(openChat).toHaveBeenCalledWith("server-a", expect.anything());
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["b"]);
    expect(store.snapshot().pending.a).toBeUndefined();
  });

  it("shows an error in the card when accept fails", async () => {
    const { store, port, openChat } = setup([invitation("a", 1)]);
    await store.refresh();
    port.accept.mockRejectedValueOnce(new Error("network"));
    await store.accept("a");
    expect(openChat).not.toHaveBeenCalled();
    expect(store.snapshot().errors.a).toBe("failed accept");
    expect(store.snapshot().invitations).toHaveLength(1);
  });

  it("takes the card away with a notice when accept answers invite_invalid", async () => {
    const { store, port, openChat } = setup([invitation("a", 2), invitation("b", 1)]);
    await store.refresh();
    port.accept.mockRejectedValueOnce(Object.assign(new Error("404 invite_invalid"), { code: "invite_invalid" }));
    await store.accept("a");
    expect(openChat).not.toHaveBeenCalled();
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["b"]);
    expect(store.snapshot().notice?.kind).toBe("invalid");
    expect(store.snapshot().errors.a).toBeUndefined();
  });

  it("tells that the invitation was taken back when accept fails after the card went away", async () => {
    const { store, port, setList } = setup([invitation("a", 1)]);
    await store.refresh();
    let fail: (error: Error) => void = () => undefined;
    port.accept.mockImplementationOnce(() => new Promise((_resolve, reject) => (fail = reject)));
    const done = store.accept("a");
    setList([]);
    await store.refresh();
    expect(store.snapshot().invitations).toHaveLength(0);
    fail(new Error("gone"));
    await done;
    expect(store.snapshot().notice?.kind).toBe("takenBack");
  });

  it("removes a card that was answered on another device or taken back, without a message", async () => {
    const { store, setList, timers } = setup([invitation("a", 2), invitation("b", 1)]);
    await store.refresh();
    setList([invitation("b", 1)]);
    await store.refresh();
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["b"]);
    expect(store.snapshot().notice).toBeNull();
    expect(timers.filter((timer) => timer.live && timer.ms > INVITATION_SEEN_DELAY_MS)).toHaveLength(0);
  });

  it("keeps the message of an own decline when another card goes away", async () => {
    const { store, setList } = setup([invitation("a", 2), invitation("b", 1)]);
    await store.refresh();
    await store.decline("a");
    setList([]);
    await store.refresh();
    expect(store.snapshot().notice?.kind).toBe("declined");
  });

  it("declines at once and offers Block", async () => {
    const { store, port } = setup([invitation("a", 1)]);
    await store.refresh();
    const done = store.decline("a");
    expect(store.snapshot().invitations).toHaveLength(0);
    expect(store.snapshot().notice?.kind).toBe("declined");
    await done;
    await store.block();
    expect(port.decline).toHaveBeenNthCalledWith(1, { inviteId: "a", block: false });
    expect(port.decline).toHaveBeenNthCalledWith(2, { inviteId: "a", block: true });
    expect(store.snapshot().notice?.kind).toBe("blocked");
  });

  it("brings the card back with an error when decline fails", async () => {
    const { store, port } = setup([invitation("a", 1)]);
    await store.refresh();
    port.decline.mockRejectedValueOnce(new Error("network"));
    await store.decline("a");
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["a"]);
    expect(store.snapshot().errors.a).toBe("failed decline");
    expect(store.snapshot().notice).toBeNull();
  });

  it("keeps a declined card hidden while the service still lists it", async () => {
    const { store } = setup([invitation("a", 1)]);
    await store.refresh();
    await store.decline("a");
    await store.refresh();
    expect(store.snapshot().invitations).toHaveLength(0);
  });

  it("sends seen once after 1 second of being visible", async () => {
    const { store, port, timers } = setup([invitation("a", 1)]);
    await store.refresh();
    store.setVisible(["a"]);
    expect(timers[0]?.ms).toBe(INVITATION_SEEN_DELAY_MS);
    store.setVisible([]);
    expect(timers[0]?.live).toBe(false);
    store.setVisible(["a"]);
    timers[1]?.run();
    store.setVisible(["a"]);
    store.setVisible([]);
    store.setVisible(["a"]);
    expect(port.seen).toHaveBeenCalledTimes(1);
    expect(port.seen).toHaveBeenCalledWith({ inviteIds: ["a"] });
    expect(timers).toHaveLength(2);
  });

  it("clears everything on reset and drops a late answer of the old account", async () => {
    const { store, port } = setup([invitation("a", 1)]);
    let release: (value: { supported: boolean; invitations: IncomingChatInvitation[] }) => void = () => undefined;
    port.list.mockImplementationOnce(() => new Promise((resolve) => (release = resolve)));
    const reading = store.refresh();
    store.reset();
    release({ supported: true, invitations: [invitation("old", 1)] });
    await reading;
    expect(store.snapshot().invitations).toHaveLength(0);
    await store.refresh();
    expect(store.snapshot().invitations.map((item) => item.inviteId)).toEqual(["a"]);
  });

  it("reads one at a time and reads again once", async () => {
    const { store, port } = setup([invitation("a", 1)]);
    const first = store.refresh();
    void store.refresh();
    void store.refresh();
    await first;
    await Promise.resolve();
    expect(port.list.mock.calls.length).toBeLessThanOrEqual(2);
  });

  it("opens the server, not a chat, after the person accepts an invitation to a whole server", async () => {
    const server: IncomingChatInvitation = { ...invitation("s", 1), kind: "server", role: "admin" };
    const openChat = vi.fn();
    const openServer = vi.fn();
    const store = createInvitationsStore({
      port: {
        list: async () => ({ supported: true, invitations: [server, invitation("c", 2)] }),
        seen: async () => undefined,
        accept: async ({ inviteId }) => ({ serverId: `server-${inviteId}` }),
        decline: async () => undefined,
      },
      openChat,
      openServer,
      errorText: () => "failed",
    });
    await store.refresh();
    await store.accept("s");
    expect(openServer).toHaveBeenCalledWith("server-s");
    expect(openChat).not.toHaveBeenCalled();
    await store.accept("c");
    expect(openChat).toHaveBeenCalledWith("server-c", "Host One");
    expect(openServer).toHaveBeenCalledTimes(1);
  });

  it("shows a card for a whole server with its kind and role, and a chat card without them", () => {
    const snapshot = {
      supported: true,
      invitations: [{ ...invitation("s", 2), kind: "server" as const, role: "admin" as const }, invitation("c", 1)],
      pending: {},
      errors: {},
      notice: null,
    };
    const [serverCard, chatCard] = toSidebarInvitations(snapshot, "Somebody", 2);
    expect(serverCard).toMatchObject({ kind: "server", role: "admin", chatName: "Chat s" });
    expect(chatCard && "kind" in chatCard).toBe(false);
  });
});
