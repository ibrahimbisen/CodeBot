import type { AttachmentSummary } from "@codebot/contracts/ipc";
import { AttachmentCards, type AttachmentMediaSource } from "@codebot/ui/features/conversation/AttachmentCards";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { expect, it } from "vitest";

const sound: AttachmentSummary = {
  id: "sound-1",
  name: "tone.mp3",
  mimeType: "audio/mpeg",
  size: 2_048,
  kind: "file",
  previewKind: "none",
  previewUrl: null,
};

async function settle() {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  flush();
}

it("says when a sound file cannot load, and plays it at the next try", async () => {
  const [url, setUrl] = createSignal<string | undefined>(undefined);
  let found = false;
  const source: AttachmentMediaSource = {
    url,
    load: async () => {
      if (found) setUrl("blob:tone");
      return found;
    },
    thumbnailLimit: 0,
    generatedImageLimit: 0,
    mediaLimit: 1_000_000,
  };
  render(() => (
    <AttachmentCards
      attachments={[sound]}
      mediaSource={source}
      onPreview={() => undefined}
      onAction={() => undefined}
    />
  ));
  expect(screen.getByText("2 KB")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Play tone.mp3" }));
  await settle();
  expect(screen.getByText("Could not play this file")).toBeTruthy();

  found = true;
  fireEvent.click(screen.getByRole("button", { name: "Play tone.mp3" }));
  await settle();
  expect(screen.queryByText("Could not play this file")).toBeNull();
  expect(screen.getByLabelText("tone.mp3").getAttribute("src")).toBe("blob:tone");
});
