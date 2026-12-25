import { Popover, Tabs } from "@codebot/ui";
import {
  createFirstAgentDraft,
  FIRST_AGENT_SUGGESTIONS,
  FirstAgentSetup,
} from "@codebot/ui/features/agents/FirstAgentSetup";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { expect, it, vi } from "vitest";
import { STORY_AGENT_STATUS, STORY_MODELS } from "../../preview/fixtures";

const pressEscape = (target: Element) => fireEvent.keyDown(target, { key: "Escape", code: "Escape" });

it("closes the open model list and keeps the form of the new agent", async () => {
  const cancel = vi.fn();
  render(() => (
    <FirstAgentSetup
      value={createFirstAgentDraft(() => 0)}
      suggestions={FIRST_AGENT_SUGGESTIONS}
      mode="additional"
      modelOptions={STORY_MODELS}
      agentStatus={STORY_AGENT_STATUS}
      onChange={() => {}}
      onSubmit={() => {}}
      onCancel={cancel}
    />
  ));
  fireEvent.click(screen.getByRole("button", { name: /^Agent model: /u }));
  await screen.findByRole("dialog");

  pressEscape(document.body);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(cancel).not.toHaveBeenCalled();

  pressEscape(document.body);
  expect(cancel).toHaveBeenCalledOnce();
});

it("closes an open list when the focus is on a tab", async () => {
  render(() => (
    <>
      <Tabs.Root>
        <Tabs.List>
          <Tabs.Trigger value="files">Files</Tabs.Trigger>
        </Tabs.List>
      </Tabs.Root>
      <Popover.Root defaultOpen>
        <Popover.Trigger>Pinned</Popover.Trigger>
        <Popover.Portal>
          <Popover.Content onOpenAutoFocus={(event) => event.preventDefault()}>Three messages</Popover.Content>
        </Popover.Portal>
      </Popover.Root>
    </>
  ));
  await screen.findByText("Three messages");

  pressEscape(screen.getByRole("tab", { name: "Files" }));
  await waitFor(() => expect(screen.queryByText("Three messages")).toBeNull());
});
