// The dock chat takes a pasted picture through the code of the main chat: limits, upload and error text.
import type { AttachmentDataInput, DraftAttachment } from "@codebot/contracts/ipc";
import { describe, expect, it, vi } from "vitest";
import { createAgentDockFiles } from "./agent-dock-files";

const picture = (id: string): DraftAttachment => ({
  id,
  name: "image.png",
  size: 3,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: null,
});

function setup(importData: (data: AttachmentDataInput[], server?: string) => Promise<DraftAttachment[]>) {
  const agent = {
    importAttachmentData: vi.fn(importData),
    discardDraftAttachment: vi.fn(async (_id: string, _server?: string) => undefined),
  };
  return { agent, files: createAgentDockFiles(() => "local", agent) };
}

const request = (file: File, text = "hi ") => ({
  files: [file],
  text: () => text,
  attached: (): DraftAttachment[] => [],
  selection: { start: text.length, end: text.length },
  key: "agent:a1",
  setPreviews: () => {},
});

describe("agent dock pasted files", () => {
  it("imports a pasted picture and leaves the text alone (the picture shows once, as a thumbnail)", async () => {
    const { agent, files } = setup(async () => [picture("d1")]);
    const answer = await files.paste(
      request(new File([new Uint8Array([1, 2, 3])], "image.png", { type: "image/png" })),
    );
    expect(agent.importAttachmentData).toHaveBeenCalledOnce();
    expect(answer.accepted.map((file) => file.id)).toEqual(["d1"]);
    expect(answer.result).toBeUndefined();
    expect(answer.error).toBeUndefined();
  });

  it("puts the chip of a file that is no picture in the text", async () => {
    const { files } = setup(async () => [{ ...picture("d2"), name: "notes.pdf", kind: "file", previewKind: "pdf" }]);
    const answer = await files.paste(
      request(new File([new Uint8Array([1])], "notes.pdf", { type: "application/pdf" })),
    );
    expect(answer.result?.value).toContain("attachment:d2");
    expect(answer.result?.value.startsWith("hi ")).toBe(true);
  });

  it("shows the error of the main chat and keeps the typed text when the import fails", async () => {
    const { files } = setup(async () => {
      throw new Error("Upload failed.");
    });
    const answer = await files.paste(request(new File([new Uint8Array([1])], "image.png", { type: "image/png" })));
    expect(answer.accepted).toEqual([]);
    expect(answer.result).toBeUndefined();
    expect(answer.error).toContain("Upload failed");
  });
});
