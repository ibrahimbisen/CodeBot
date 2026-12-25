import type { ProviderAccountUse } from "@codebot/contracts/ipc";
import type { ProviderAccountActions } from "@codebot/ui/components/provider-accounts";
import { AccountUsageDetails } from "@codebot/ui/features/account/AccountUsageDetails";
import {
  type AccountUsageProviderRow,
  accountUsageCardRows,
  accountUsageProviderRows,
} from "@codebot/ui/features/account/account-usage-view";
import { ProviderSettingsPage } from "@codebot/ui/features/settings/ProviderSettingsPage";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { createSwitchAccount } from "./switch-account";

const HOME = "default";
const WORK = "a0123456789abcdef";
const accounts = [
  { id: HOME, label: "Home", email: null, state: "connected" as const, message: null },
  { id: WORK, label: "Work", email: null, state: "connected" as const, message: null },
];
const use = (change: Partial<ProviderAccountUse> = {}): ProviderAccountUse => ({
  inUse: HOME,
  waiting: [],
  blocked: [],
  paid: [],
  moved: 0,
  fixed: 0,
  ...change,
});

const rows = (accountUse: ProviderAccountUse | undefined) => {
  const providers = [{ id: "claude", state: "available", accounts, ...(accountUse ? { accountUse } : {}) }];
  return accountUsageCardRows(accountUsageProviderRows({ limits: [] }, providers), providers);
};

function popup(accountUse: ProviderAccountUse | undefined) {
  const onUse = vi.fn<(row: AccountUsageProviderRow, computerId?: string) => void>();
  render(() => (
    <AccountUsageDetails
      rows={rows(accountUse)}
      loading={false}
      error={null}
      refreshActive={false}
      refreshDisabled
      onRefresh={() => undefined}
      onUse={onUse}
      title={<h2>Usage</h2>}
    />
  ));
  return onUse;
}

const button = (name: string) => screen.queryByRole("button", { name: new RegExp(`Use the account Claude · ${name}`) });

const press = (name: string) => {
  const found = button(name);
  if (!found) throw new Error("no button");
  fireEvent.click(found);
};

describe("the usage pop-up", () => {
  it("offers each account that is not in use, by name", () => {
    const onUse = popup(use());
    expect(button("Home")).toBeNull();
    const work = button("Work");
    if (!work) throw new Error("no button");
    expect(work.textContent).toBe("Use this account");
    fireEvent.click(work);
    expect(onUse.mock.calls[0]?.[0].accountId).toBe(WORK);
  });

  it("says how many agents still change, and only then not 'In use'", () => {
    popup(use({ inUse: WORK, waiting: ["Ada", "Bo"], moved: 3 }));
    const status = screen.getByText("Switching. 2 agents change on their next message");
    expect(status.getAttribute("title")).toBe("Still to change: Ada and Bo");
    expect(screen.queryByText("In use")).toBeNull();
    expect(button("Work")).toBeNull();
    expect(button("Home")).not.toBeNull();
  });

  it("shows 'In use' when all agents changed", () => {
    popup(use({ inUse: WORK }));
    expect(screen.getByText("In use")).toBeTruthy();
    expect(screen.queryByText(/Switching\./u)).toBeNull();
  });

  it("turns the button off with a reason", () => {
    popup(use({ blocked: [{ accountId: WORK, reason: "limit", resetsAt: Date.now() / 1000 + 7_200 }] }));
    expect(button("Work")?.hasAttribute("disabled")).toBe(true);
    expect(screen.getByText(/Limit reached\. Resets in [12]h/u)).toBeTruthy();
  });

  it("has no button for a computer without the feature", () => {
    popup(undefined);
    expect(screen.queryByRole("button", { name: /Use the account/u })).toBeNull();
  });
});

describe("an account that is billed per request", () => {
  function show(paid: string[]) {
    const run = vi.fn(async () => use({ inUse: WORK, moved: 2 }));
    render(() => {
      const switchAccount = createSwitchAccount(run);
      return (
        <>
          <AccountUsageDetails
            rows={rows(use({ paid }))}
            loading={false}
            error={null}
            refreshActive={false}
            refreshDisabled
            onRefresh={() => undefined}
            onUse={switchAccount.choose}
            title={<h2>Usage</h2>}
          />
          {switchAccount.dialog()}
        </>
      );
    });
    return run;
  }

  it("is used only after a clear question", async () => {
    const run = show([WORK]);
    press("Work");
    await screen.findByRole("heading", { name: "Use Work?" });
    expect(screen.getByText("Each request with this account costs money.")).toBeTruthy();
    expect(run).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Use this account" }));
    await waitFor(() =>
      expect(run).toHaveBeenCalledWith({ provider: "claude", accountId: WORK, acceptCost: true }, undefined),
    );
  });

  it("is not asked about for a plan", () => {
    const run = show([]);
    press("Work");
    expect(run).toHaveBeenCalledWith({ provider: "claude", accountId: WORK }, undefined);
  });
});

describe("the accounts in the provider settings", () => {
  it("moves to the chosen account and names the agents that still change", async () => {
    const [accountUse, setAccountUse] = createSignal(use());
    const useAccount = vi.fn<NonNullable<ProviderAccountActions["use"]>>(async () => {
      setAccountUse(use({ inUse: WORK, waiting: ["Ada"], moved: 2 }));
    });
    const actions: ProviderAccountActions = {
      connect: async () => undefined,
      cancel: async () => undefined,
      rename: async () => undefined,
      remove: async () => undefined,
      use: useAccount,
    };
    render(() => (
      <ProviderSettingsPage
        options={[{ id: "claude", name: "Claude", state: "available", accounts, accountUse: accountUse() }]}
        openRequest={{ provider: "claude", request: 1 }}
        accountActions={actions}
      />
    ));
    fireEvent.click(screen.getByRole("button", { name: "Use the account Work" }));
    await waitFor(() => expect(useAccount).toHaveBeenCalledWith("claude", WORK, false));
    await screen.findByText("2 agents move to Work.");
    expect(screen.getByText(/Still to change: Ada/u)).toBeTruthy();
    expect(screen.queryByText("In use")).toBeNull();
  });
});
