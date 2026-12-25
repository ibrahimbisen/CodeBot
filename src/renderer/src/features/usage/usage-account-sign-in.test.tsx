import { AccountUsageDetails } from "@codebot/ui/features/account/AccountUsageDetails";
import { accountUsageCardRows, accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { signInUsageRow, withAccountSignIn } from "./usage-account-sign-in";

const providers = [
  {
    id: "claude",
    state: "available",
    accounts: [
      { id: "default", label: "Home", email: null, state: "connected" as const, message: null },
      { id: "added-1", label: "Work", email: null, state: "signed-out" as const, message: null },
    ],
  },
];
const cardRows = accountUsageCardRows(accountUsageProviderRows({ limits: [] }, providers), providers);

function actions(local: boolean) {
  return {
    connect: vi.fn(async () => undefined),
    cancel: async () => undefined,
    rename: async () => undefined,
    remove: async () => undefined,
    local,
  };
}

function show(accounts: ReturnType<typeof actions> | undefined) {
  const connectProvider = vi.fn(async () => undefined);
  const showHostSignIn = vi.fn();
  render(() => (
    <AccountUsageDetails
      rows={withAccountSignIn(cardRows, accounts)}
      loading={false}
      error={null}
      refreshActive={false}
      refreshDisabled
      onRefresh={() => undefined}
      onSignIn={(row) => void signInUsageRow(row, { connectProvider, accounts, showHostSignIn })}
      title={<h2>Usage</h2>}
    />
  ));
  return { connectProvider, showHostSignIn };
}

const signIn = () => screen.queryByRole("button", { name: /Sign in to Claude · Work/ });

describe("sign in from the row of an added account", () => {
  it("signs in that account on this computer", () => {
    const accounts = actions(true);
    const { connectProvider, showHostSignIn } = show(accounts);
    const button = signIn();
    if (!button) throw new Error("no sign-in button");
    fireEvent.click(button);
    expect(accounts.connect).toHaveBeenCalledWith("claude", "added-1");
    expect(connectProvider).not.toHaveBeenCalled();
    expect(showHostSignIn).not.toHaveBeenCalled();
  });

  it("shows the sign-in page of a joined server", () => {
    const accounts = actions(false);
    const { showHostSignIn } = show(accounts);
    const button = signIn();
    if (!button) throw new Error("no sign-in button");
    fireEvent.click(button);
    expect(showHostSignIn).toHaveBeenCalledWith("claude");
    expect(accounts.connect).toHaveBeenCalledWith("claude", "added-1");
  });

  it("keeps only the words for a user who may not manage accounts", () => {
    show(undefined);
    expect(signIn()).toBeNull();
    expect(screen.getByText("Sign in required")).toBeTruthy();
  });
});
