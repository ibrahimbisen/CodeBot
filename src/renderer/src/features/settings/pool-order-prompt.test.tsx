import type { ProviderAccountPool } from "@codebot/contracts/ipc";
import { PoolOrderPrompt } from "@codebot/ui/components/PoolOrderPrompt";
import type { ProviderAccountActions } from "@codebot/ui/components/provider-accounts";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";

const accounts = [
  { id: "default", label: "Private", email: "ada@example.com", state: "connected" as const, message: null },
  { id: "a0123456789abcdef", label: "Work", email: "ada@work.example.com", state: "connected" as const, message: null },
];

function show(orderSupported: boolean, pool: Partial<ProviderAccountPool> = {}) {
  const setPool = vi.fn(async () => undefined);
  const actions: ProviderAccountActions = {
    connect: async () => undefined,
    cancel: async () => undefined,
    rename: async () => undefined,
    remove: async () => undefined,
    setPool,
    orderSupported,
  };
  render(() => (
    <PoolOrderPrompt
      provider="claude"
      accounts={accounts}
      pool={{ leftOut: [], inUse: "default", order: ["default", "a0123456789abcdef"], ask: true, ...pool }}
      actions={actions}
      onError={() => undefined}
    />
  ));
  return setPool;
}

const title = () => screen.queryByRole("heading", { name: "Which account should be used first?" });

describe("the question for the pool order", () => {
  it("is not shown for a server that has no order", () => {
    show(false);
    expect(title()).toBeNull();
  });

  it("is not shown while the pool has one account", () => {
    show(true, { leftOut: ["default"], payPerUse: ["default"] });
    expect(title()).toBeNull();
  });

  it("says which account costs money", () => {
    show(true, { payPerUse: ["default"] });
    expect(screen.getAllByText("Each request with this account costs money.")).toHaveLength(1);
  });

  it("saves the order that the person moved", async () => {
    const setPool = show(true);
    expect(title()).not.toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Work.*up|up.*Work/i }));
    await new Promise((done) => setTimeout(done, 0));
    fireEvent.click(screen.getByRole("button", { name: "Save order" }));
    expect(setPool).toHaveBeenCalledWith("claude", true, [], ["a0123456789abcdef", "default"]);
  });
});
