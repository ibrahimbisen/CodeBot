import type { ProviderAccountPool } from "@codebot/contracts/ipc";
import type { ProviderAccountActions } from "@codebot/ui/components/provider-accounts";
import { ProviderSettingsPage } from "@codebot/ui/features/settings/ProviderSettingsPage";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";

const PLAN = "a0123456789abcdef";
const SECOND_PLAN = "b0123456789abcdef";
const RULE = /Agents never change to an API key that you pay for by use, unless you add it to the pool\./u;

const account = (id: string, label: string) => ({ id, label, email: null, state: "connected" as const, message: null });

function show(initial: ProviderAccountPool, plans = [account(PLAN, "Work")]) {
  const [pool, savePool] = createSignal<ProviderAccountPool | undefined>(initial);
  const setPool = vi.fn<NonNullable<ProviderAccountActions["setPool"]>>(async (_provider, enabled, leftOut) => {
    savePool(enabled ? { ...initial, leftOut: [...leftOut] } : undefined);
  });
  const accountActions: ProviderAccountActions = {
    connect: async () => undefined,
    cancel: async () => undefined,
    rename: async () => undefined,
    remove: async () => undefined,
    setPool,
    orderSupported: true,
  };
  render(() => (
    <ProviderSettingsPage
      options={[
        {
          id: "codex",
          name: "Codex",
          state: "available",
          accounts: [account("default", "My key"), ...plans],
          accountPool: pool(),
        },
      ]}
      openRequest={{ provider: "codex", request: 1 }}
      accountActions={accountActions}
    />
  ));
  return setPool;
}

const openMenu = (name: string) =>
  fireEvent.keyDown(screen.getByRole("button", { name: `More actions for ${name}` }), { key: "Enter" });

describe("an account that costs money for each request", () => {
  const paid = { leftOut: ["default"], inUse: PLAN, order: [PLAN, "default"], payPerUse: ["default"] };

  it("goes into the pool only after a clear question", async () => {
    const setPool = show(paid);
    expect(screen.getByText(RULE)).not.toBeNull();
    expect(screen.getByText("Each request with this account costs money.")).not.toBeNull();
    openMenu("My key");
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Add to pool…" }), { key: "Enter" });
    await screen.findByRole("heading", { name: "Add My key to the pool?" });
    expect(setPool).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Add to pool" }));
    await waitFor(() => expect(setPool).toHaveBeenCalledWith("codex", true, []));
    await waitFor(() => expect(screen.queryByText(RULE)).toBeNull());
    expect(screen.queryByRole("heading", { name: "Which account should be used first?" })).toBeNull();
  });

  it("leaves a plan account as easy to put back as before", async () => {
    const setPool = show({ ...paid, leftOut: ["default", SECOND_PLAN] }, [
      account(PLAN, "Work"),
      account(SECOND_PLAN, "Team"),
    ]);
    openMenu("Team");
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Put back in pool" }), { key: "Enter" });
    await waitFor(() => expect(setPool).toHaveBeenCalledWith("codex", true, ["default"]));
  });

  it("has no text in a pool of plans", () => {
    show({ leftOut: [], inUse: PLAN, order: ["default", PLAN] });
    expect(screen.queryByText(RULE)).toBeNull();
    expect(screen.queryByText("Each request with this account costs money.")).toBeNull();
  });
});
