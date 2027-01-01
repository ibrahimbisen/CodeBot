import type { InvitePreview } from "@codebot/contracts/ipc";
import { JoinServerDialog } from "@codebot/ui/features/servers/JoinServerDialog";
import { cleanup, render } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, expect, it, vi } from "vitest";

afterEach(() => cleanup());

async function pass(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flush();
  }
}

it("shows the newest invitation link that the system opened", async () => {
  const [inviteUrl, setInviteUrl] = createSignal("codebot://join?invite=first");
  const onPreview = vi.fn(
    async (input: { inviteUrl: string }): Promise<InvitePreview> => ({
      serverId: "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b",
      serverName: input.inviteUrl.endsWith("first") ? "First" : "Second",
      apiHostname: "account.example.test",
      role: "member",
      expiresAt: new Date(Date.now() + 60_000).toISOString(),
      emailBound: false,
      permanent: false,
    }),
  );
  render(() => (
    <JoinServerDialog
      inviteUrl={inviteUrl()}
      accountEmail="ann@example.test"
      onClose={() => undefined}
      onPreview={onPreview}
      onJoin={async () => undefined}
    />
  ));
  await pass();
  expect(document.body.textContent).toContain("First");
  setInviteUrl("codebot://join?invite=second");
  await pass();
  expect(onPreview).toHaveBeenLastCalledWith({ inviteUrl: "codebot://join?invite=second" });
  expect(document.body.textContent).toContain("Second");
  expect(onPreview).toHaveBeenCalledTimes(2);
});
