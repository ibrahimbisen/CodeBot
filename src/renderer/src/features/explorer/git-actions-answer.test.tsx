import type { ExplorerGitActionResult } from "@codebot/contracts/ipc";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createMockExplorer } from "../../preview/mock-explorer";
import { ChatChangesPanel } from "./ChatChangesPanel";
import type { ExplorerPort } from "./explorer-port";

const PUSHED: ExplorerGitActionResult = {
  commit: "0123456789abcdef0123456789abcdef01234567",
  branch: "fix/cart-total",
  pushed: true,
  upstreamSet: true,
  pullRequestUrl: null,
  compareUrl: null,
  pullRequestError: null,
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

async function commitAndPush(agentId: string) {
  const base = createMockExplorer();
  const run = Promise.withResolvers<ExplorerGitActionResult>();
  const listeners = new Set<Parameters<ExplorerPort["onChanged"]>[0]>();
  let clean = false;
  const port: ExplorerPort = {
    ...base,
    onChanged: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    gitStatus: async (input, serverId) => {
      const status = await base.gitStatus(input, serverId);
      return clean ? { ...status, files: [] } : status;
    },
    gitActionRun: () => {
      clean = true;
      for (const listener of listeners)
        listener({
          serverId: "local",
          scope: { agentId },
          directories: [],
          files: [],
          roots: false,
          git: true,
          overflow: false,
        });
      return run.promise;
    },
  };
  vi.stubGlobal("codebot", {
    explorer: port,
    agent: {
      draftGitText: async () => ({
        message: "Update the cart total",
        branch: "fix/cart-total",
        title: null,
        body: null,
      }),
    },
    openUrl: async () => undefined,
  });
  render(() => (
    <ChatChangesPanel serverId="local" scope={{ agentId }} port={port} since={null} onOpenDiff={() => undefined} />
  ));
  fireEvent.click(await screen.findByRole("button", { name: "Commit & push" }));
  const dialog = await screen.findByRole("dialog");
  const start = within(dialog).getByRole("button", { name: "Commit & push" });
  await waitFor(() => expect(start).toBeEnabled());
  fireEvent.click(start);
  await screen.findByText("No changes. The working tree is clean.");
  return run;
}

describe("the window for commit and push", () => {
  it("shows why the push failed when the commit already made the tree clean", async () => {
    const run = await commitAndPush("failed-push");
    run.reject(new Error("The server refuses this push."));
    expect(await within(screen.getByRole("dialog")).findByText("The server refuses this push.")).toBeInTheDocument();
  });

  it("says that the branch is pushed when the tree is clean", async () => {
    const run = await commitAndPush("good-push");
    run.resolve(PUSHED);
    const dialog = within(screen.getByRole("dialog"));
    expect(await dialog.findByText("The branch is pushed, and its upstream is set.")).toBeInTheDocument();
    expect(dialog.getByText("Commit 0123456789ab is on fix/cart-total.")).toBeInTheDocument();
  });
});
