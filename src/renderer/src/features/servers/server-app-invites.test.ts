import type { SentChatInvitation, ServerInvitationInput, ServerInvitations } from "@codebot/contracts/chat-invitations";
import { createFormat, translateFor } from "@codebot/i18n";
import { createRoot, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { InviteRow } from "../people/invitable-people";
import { createServerAppInvites, serverInviteStateView } from "./server-app-invites";

const NOW = 1_800_000_000_000;

function sent(id: string, patch: Partial<SentChatInvitation> = {}): SentChatInvitation {
  return {
    kind: "server",
    role: "member",
    inviteId: id,
    email: `${id}@example.test`,
    userId: null,
    name: null,
    state: "sent",
    stateAt: NOW,
    createdAt: NOW,
    expiresAt: NOW + 86_400_000,
    delivery: "app",
    ...patch,
  };
}

function row(key: string, patch: Partial<InviteRow> = {}): InviteRow {
  return {
    key,
    kind: "person",
    memberId: null,
    userId: `user-${key}`,
    email: `${key}@example.test`,
    name: key,
    avatarUrl: null,
    group: "known",
    unconfirmed: false,
    ...patch,
  };
}

async function settle(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await Promise.resolve();
    flush();
  }
}

function setup(answer: (input: ServerInvitationInput) => Promise<ServerInvitations>) {
  const server = vi.fn(answer);
  const revoke = vi.fn(async () => undefined);
  let serverId: string | null = "server-1";
  const store = createRoot(() =>
    createServerAppInvites({ api: () => ({ server }), serverId: () => serverId, revoke, now: () => NOW }),
  );
  return { store, server, revoke, switchTo: (id: string | null) => (serverId = id) };
}

describe("the invitations of a server to the app of a person", () => {
  it("is not supported until the service says so, and not for an old service", async () => {
    const { store } = setup(async () => ({ supported: false, invitations: [] }));
    expect(store.supported()).toBeUndefined();
    await store.load();
    expect(store.supported()).toBe(false);
  });

  it("is not supported when the call fails", async () => {
    const { store } = setup(async () => {
      throw new Error("too old");
    });
    await store.load();
    expect(store.supported()).toBe(false);
  });

  it("sends a person by ID with the role, and shows the row as invited", async () => {
    const { store, server } = setup(async (input) =>
      input.action === "list"
        ? { supported: true, invitations: [] }
        : { supported: true, invitations: [sent("a")], sent: sent("a"), inviteUrl: "codebot://join?invite=a" },
    );
    await store.load();
    expect(await store.invite(row("a"), "admin")).toBe(true);
    flush();
    expect(server).toHaveBeenLastCalledWith({
      serverId: "server-1",
      action: "invite",
      role: "admin",
      userId: "user-a",
    });
    expect(store.stateOf(row("a")).phase).toBe("invited");
    expect(store.stateOf(row("a")).link).toBeNull();
    expect(store.list().map((entry) => entry.inviteId)).toEqual(["a"]);
  });

  it("sends a typed email, and hands the link to the owner when the person has no app card", async () => {
    const { store, server } = setup(async () => ({
      supported: true,
      invitations: [sent("t", { delivery: "link" })],
      sent: sent("t", { delivery: "link" }),
      inviteUrl: "codebot://join?invite=t",
    }));
    const typed = row("t", { kind: "typed", userId: null, group: "typed" });
    await store.invite(typed, "member");
    expect(server).toHaveBeenCalledWith({
      serverId: "server-1",
      action: "invite",
      role: "member",
      email: "t@example.test",
    });
    expect(store.stateOf(typed)).toMatchObject({ phase: "invited", link: "codebot://join?invite=t" });
  });

  it("shows the reason in plain words when the service refuses, and lets the owner try again", async () => {
    const { store } = setup(async () => {
      throw Object.assign(new Error("Too many invitations."), { code: "invite_limit_reached" });
    });
    await store.invite(row("a"), "member");
    expect(store.stateOf(row("a")).phase).toBe("idle");
    expect(store.stateOf(row("a")).error).toBeTruthy();
  });

  it("marks a person with an open invitation, and not a person whose invitation ended", async () => {
    const { store } = setup(async () => ({
      supported: true,
      invitations: [sent("a", { userId: "user-a", state: "seen" }), sent("b", { state: "declined" })],
    }));
    await store.load();
    flush();
    expect(store.stateOf(row("a")).phase).toBe("invited");
    expect(store.stateOf(row("b")).phase).toBe("idle");
  });

  it("cancels with the call that revokes a link, then reads the list again", async () => {
    let list = [sent("a")];
    const { store, revoke, server } = setup(async () => ({ supported: true, invitations: list }));
    await store.load();
    list = [];
    expect(await store.cancel("a")).toBe(true);
    expect(revoke).toHaveBeenCalledWith("a");
    expect(server).toHaveBeenCalledTimes(2);
    expect(store.list()).toEqual([]);
  });

  it("keeps the invitation and says why when the cancel fails", async () => {
    const { store, revoke } = setup(async () => ({ supported: true, invitations: [sent("a")] }));
    await store.load();
    revoke.mockRejectedValueOnce(new Error("offline"));
    expect(await store.cancel("a")).toBe(false);
    expect(store.list()).toHaveLength(1);
    expect(store.error()).toBeTruthy();
  });

  it("forgets the answer of another server that arrives late", async () => {
    const releases: ((value: ServerInvitations) => void)[] = [];
    const { store, switchTo } = setup(
      () =>
        new Promise<ServerInvitations>((resolve) => {
          releases.push(resolve);
        }),
    );
    const first = store.load();
    switchTo("server-2");
    const second = store.load();
    releases[1]?.({ supported: true, invitations: [sent("new")] });
    await second;
    releases[0]?.({ supported: true, invitations: [sent("old")] });
    await first;
    await settle();
    expect(store.list().map((entry) => entry.inviteId)).toEqual(["new"]);
  });
});

describe("the line for one invitation", () => {
  const t = translateFor("en");
  const format = createFormat("en");
  const view = (patch: Partial<SentChatInvitation>) => serverInviteStateView(sent("a", patch), NOW + 1_000, t, format);

  it("tells invited, seen, accepted, declined and expired, and offers cancel only while it is open", () => {
    expect(view({ state: "delivered" })).toMatchObject({ open: true, again: false });
    expect(view({ state: "seen" }).text).toContain("Seen");
    expect(view({ state: "joined" })).toMatchObject({ open: false, again: false });
    expect(view({ state: "joined" }).text).toContain("Accepted");
    expect(view({ state: "declined" })).toMatchObject({ open: false, again: true });
    expect(view({ state: "expired" })).toMatchObject({ open: false, again: true });
    expect(view({ state: "sent", expiresAt: NOW })).toMatchObject({ open: false, again: true });
    expect(view({ delivery: "link" }).text).toBe("Not in the app. Send them the link.");
  });
});
