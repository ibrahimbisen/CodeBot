import type { ChatRewindOffer } from "@codebot/contracts/ipc";
import type { AgentMessage } from "@codebot/ui/data";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, expect, it, vi } from "vitest";
import type { ConversationRewind } from "./conversation-rewind";
import { RewindMessageDialog } from "./RewindMessageDialog";

const message: AgentMessage = { id: "m1", author: "you", body: "hello", time: "10:00" };

function show(offer: ChatRewindOffer, run: () => Promise<void> = async () => undefined) {
  const [target, setTarget] = createSignal<AgentMessage | null>(message);
  const steps: string[] = [];
  const rewind: ConversationRewind = {
    available: () => true,
    target,
    ask: setTarget,
    close: () => setTarget(null),
    plan: async () => offer,
    run: async () => {
      steps.push("run");
      await run();
    },
    failedMessage: () => null,
    undo: () => null,
    runUndo: async () => undefined,
  };
  const draft = { apply: () => steps.push("apply"), discard: () => steps.push("discard") };
  render(() => (
    <RewindMessageDialog
      rewind={rewind}
      prepareDraft={async () => {
        steps.push("prepare");
        return draft;
      }}
      onDone={() => steps.push("done")}
    />
  ));
  return { steps, target };
}

afterEach(cleanup);

it("says how much leaves the chat and what is not undone", async () => {
  show({ laterMessages: 4, stoppingHelpers: 0, working: false, pausesWork: false });
  const text = await screen.findByText(/4 later messages leave the chat/);
  expect(text.textContent).toContain("Changed files and sent things are not undone.");
  expect(text.textContent).toContain("Nothing is sent.");
  expect(text.textContent).not.toContain("helper");
  expect(text.textContent).not.toContain("turn stops");
});

it("says before the user confirms that the turn and helpers stop", async () => {
  show({ laterMessages: 0, stoppingHelpers: 2, working: true, pausesWork: true });
  const text = await screen.findByText(/Its current turn stops/);
  expect(text.textContent).toContain("2 background helpers stop too.");
  expect(text.textContent).toContain("The running Checker or goal pauses.");
});

it("goes back first and fills the message box after that", async () => {
  const { steps, target } = show({ laterMessages: 1, stoppingHelpers: 0, working: false, pausesWork: false });
  await screen.findByText(/1 later message leave/);
  fireEvent.click(screen.getByRole("button", { name: "Go back" }));
  await vi.waitFor(() => expect(target()).toBeNull());
  expect(steps).toEqual(["prepare", "run", "apply", "done"]);
});

it("keeps the message box and says why when it fails", async () => {
  const { steps, target } = show(
    { laterMessages: 1, stoppingHelpers: 0, working: false, pausesWork: false },
    async () => {
      throw new Error("The agent is still busy with this chat. Try again in a moment.");
    },
  );
  await screen.findByText(/1 later message leave/);
  fireEvent.click(screen.getByRole("button", { name: "Go back" }));
  await screen.findByText(/still busy with this chat/);
  expect(steps).toEqual(["prepare", "run", "discard"]);
  expect(target()).not.toBeNull();
});
