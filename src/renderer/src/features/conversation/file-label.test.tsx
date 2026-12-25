import type { DraftAttachment } from "@codebot/contracts/ipc";
import { ComposerAttachmentRow } from "@codebot/ui/features/conversation/ComposerAttachmentRow";
import { render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";

const file = (name: string, previewKind: DraftAttachment["previewKind"]): DraftAttachment => ({
  id: name,
  name,
  mimeType: "text/plain",
  size: 77,
  kind: "file",
  previewKind,
  previewUrl: null,
});

describe("the label of a file in the message field", () => {
  it.each([
    ["notes.md", "MD"],
    ["sales.csv", "CSV"],
    ["readme.txt", "TXT"],
  ])("%s has the label %s", (name, label) => {
    render(() => <ComposerAttachmentRow attachments={[file(name, "text")]} onRemove={() => undefined} />);
    expect(screen.getByText(label)).toBeInTheDocument();
  });
});
