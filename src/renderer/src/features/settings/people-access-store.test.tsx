import type { PersonAccessEntry } from "@codebot/contracts/chat-invitations";
import { createRoot, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPeopleAccessStore } from "./people-access-store";

afterEach(() => vi.unstubAllGlobals());

function entry(userId: string, access: PersonAccessEntry["access"]): PersonAccessEntry {
  return {
    userId,
    email: `${userId}@example.test`,
    name: null,
    avatarUrl: null,
    access,
    unconfirmed: false,
    createdAt: 1,
  };
}

async function settle(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await Promise.resolve();
    flush();
  }
}

function open(chatInvitations: object) {
  vi.stubGlobal("codebot", { chatInvitations });
  return createRoot((dispose) => ({ store: createPeopleAccessStore(() => true), dispose }));
}

describe("the people access store", () => {
  it("shows nothing for an account that is not the owner, or for an old service", async () => {
    const { store, dispose } = open({ access: async () => ({ supported: false, truncated: false, people: [] }) });
    flush();
    await settle();
    expect(store.status()).toBe("hidden");
    expect(store.waiting()).toBe(0);
    dispose();
  });

  it("counts the people who wait, and moves a person when the owner decides", async () => {
    const setAccess = vi.fn(async () => undefined);
    const { store, dispose } = open({
      access: async () => ({
        supported: true,
        truncated: false,
        people: [entry("a", "waiting"), entry("b", "allowed")],
      }),
      setAccess,
    });
    flush();
    await settle();
    expect(store.status()).toBe("ready");
    expect(store.waiting()).toBe(1);
    await store.set("a", "allowed");
    expect(setAccess).toHaveBeenCalledWith({ userId: "a", access: "allowed" });
    expect(store.waiting()).toBe(0);
    expect(store.people().find((person) => person.userId === "a")?.access).toBe("allowed");
    dispose();
  });

  it("keeps the old state and says so when a change does not save", async () => {
    const { store, dispose } = open({
      access: async () => ({ supported: true, truncated: false, people: [entry("a", "waiting")] }),
      setAccess: async () => {
        throw new Error("offline");
      },
    });
    flush();
    await settle();
    await store.set("a", "allowed");
    expect(store.saveFailed()).toBe(true);
    expect(store.waiting()).toBe(1);
    expect(store.saving()).toBeNull();
    dispose();
  });

  it("has no switch with an old service, and saves the switch with a new one", async () => {
    const old = open({ access: async () => ({ supported: true, truncated: false, people: [] }) });
    flush();
    await settle();
    expect(old.store.status()).toBe("ready");
    expect(old.store.allowNew()).toBeNull();
    old.dispose();

    const setAllowNew = vi.fn(async () => undefined);
    const { store, dispose } = open({
      access: async () => ({ supported: true, truncated: false, people: [], allowNew: false }),
      setAllowNew,
    });
    flush();
    await settle();
    expect(store.allowNew()).toBe(false);
    await store.setAllowNew(true);
    expect(setAllowNew).toHaveBeenCalledWith({ allowNew: true });
    expect(store.allowNew()).toBe(true);
    setAllowNew.mockRejectedValueOnce(new Error("offline"));
    await store.setAllowNew(false);
    expect(store.allowNew()).toBe(true);
    expect(store.saveFailed()).toBe(true);
    expect(store.savingAllowNew()).toBe(false);
    dispose();
  });

  it("shows a failure when the list does not load", async () => {
    const { store, dispose } = open({
      access: async () => {
        throw new Error("offline");
      },
    });
    flush();
    await settle();
    expect(store.status()).toBe("failed");
    dispose();
  });
});
