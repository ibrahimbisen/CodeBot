import { attachmentThumbnail } from "@codebot/ui/features/conversation/attachment-thumbnails";
import { afterEach, describe, expect, it, vi } from "vitest";
import { importPastedFiles, pastePreviewTracker } from "./composer-actions";

// Pasting pictures must not decode the full picture for a small chip: no data URL of the whole file, and every
// thumbnail is a resized bitmap, made at most 2 at a time, with one state update for the whole paste.
function install() {
  let active = 0;
  let peak = 0;
  const bitmaps: Array<{ resizeWidth?: number }> = [];
  vi.stubGlobal("createImageBitmap", async (_file: Blob, options: { resizeWidth?: number }) => {
    bitmaps.push(options);
    active += 1;
    peak = Math.max(peak, active);
    await new Promise((resolve) => setTimeout(resolve, 5));
    active -= 1;
    return { width: 192, height: 124, close() {} };
  });
  vi.stubGlobal(
    "OffscreenCanvas",
    class {
      getContext() {
        return { drawImage() {} };
      }
      async convertToBlob() {
        return new Blob(["x"], { type: "image/png" });
      }
    },
  );
  const counter = { value: 0 };
  vi.spyOn(URL, "createObjectURL").mockImplementation(() => {
    counter.value += 1;
    return `blob:thumb-${counter.value}`;
  });
  return { bitmaps, peak: () => peak };
}

const pictures = (count: number) =>
  Array.from({ length: count }, (_, index) => new File([new Uint8Array(8)], `shot${index}.png`, { type: "image/png" }));

afterEach(() => vi.unstubAllGlobals());

describe("pasting pictures", () => {
  it("makes one small thumbnail per picture, 2 at a time, with one update", async () => {
    const seen = install();
    const reader = vi.spyOn(FileReader.prototype, "readAsDataURL");
    const updates = vi.fn();
    const tracker = pastePreviewTracker("draft", updates);
    const files = pictures(8);
    tracker.onAccepted(files);
    await vi.waitFor(() => expect(updates).toHaveBeenCalledTimes(1), { timeout: 2000 });
    expect(reader).not.toHaveBeenCalled();
    expect(seen.bitmaps).toHaveLength(8);
    expect(seen.bitmaps.every((options) => (options.resizeWidth ?? 9999) <= 256)).toBe(true);
    expect(seen.peak()).toBeLessThanOrEqual(2);
    tracker.stop();
  });

  it("shows the thumbnail of an imported picture, not the full address", async () => {
    install();
    const files = pictures(3);
    const imported = await importPastedFiles(
      files,
      () => 0,
      async (data) =>
        data.map((item, index) => ({
          id: `a${index}`,
          name: item.name,
          kind: "image" as const,
          mimeType: "image/png",
          size: 8,
          previewKind: "image" as const,
          previewUrl: `codebot-attachment://file/a${index}`,
        })),
    );
    expect(imported).toHaveLength(3);
    expect(attachmentThumbnail("a0")).toBe("");
    await vi.waitFor(() => expect(attachmentThumbnail("a2")).toMatch(/^blob:thumb-/), { timeout: 2000 });
  });
});
