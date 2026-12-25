import { MarkdownMessageText } from "@codebot/ui/features/conversation/MarkdownMessageText";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { expect, it, vi } from "vitest";

it("opens a file in a folder with a space in its name", async () => {
  const openWorkspace = vi.fn();
  const openShared = vi.fn();
  render(() => (
    <MarkdownMessageText
      body="Read [the rules](/Users/me/My Work/RULES.md), then [the report](~/CodeBot/Shared/My report/report.pdf)."
      agents={[]}
      onSelectAgent={vi.fn()}
      onOpenLink={vi.fn()}
      onOpenWorkspaceFile={openWorkspace}
      onOpenSharedFile={openShared}
    />
  ));

  fireEvent.click(await screen.findByRole("button", { name: "Open workspace file RULES.md" }));
  fireEvent.click(await screen.findByRole("button", { name: "Open shared file report.pdf" }));

  expect(openWorkspace).toHaveBeenCalledWith("/Users/me/My Work/RULES.md");
  expect(openShared).toHaveBeenCalledWith("~/CodeBot/Shared/My report/report.pdf");
});
