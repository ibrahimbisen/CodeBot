import type { LivePage, LivePagePreview, LivePagePreviewInput } from "@codebot/contracts/ipc";
import { createRoot } from "solid-js";
import { expect, it, vi } from "vitest";
import { newestLivePages } from "./LivePageFolderArt";
import { createLivePagePreviews } from "./live-page-previews";

function livePage(name: string, modifiedAt = 0): LivePage {
  const path = `/${name}.live`;
  return {
    path,
    fileId: name,
    name,
    ownerId: "a",
    ownerName: "A",
    mine: true,
    canEdit: true,
    modifiedAt,
    version: name,
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

it("asks again with retry after a failed preview", async () => {
  const answers: LivePagePreview[] = [
    { kind: "unavailable", reason: "failed" },
    { kind: "image", url: "data:image/jpeg;base64,AA" },
  ];
  const request = vi.fn(
    async (_input: LivePagePreviewInput): Promise<LivePagePreview> => answers.shift() ?? { kind: "none" },
  );
  await createRoot(async (dispose) => {
    const previews = createLivePagePreviews(request);
    const page = livePage("news");
    previews.show(page);
    await settle();
    expect(previews.entry(page)?.preview).toEqual({ kind: "unavailable", reason: "failed" });
    previews.retry(page);
    await settle();
    expect(request).toHaveBeenLastCalledWith({ path: "/news.live", fileId: "news", version: "news", retry: true });
    expect(previews.entry(page)?.preview).toEqual({ kind: "image", url: "data:image/jpeg;base64,AA" });
    previews.dispose();
    dispose();
  });
});

it("puts the newest pages of a folder first, three at most", () => {
  const pages = [livePage("a", 1), livePage("b", 4), livePage("c", 2), livePage("d", 3)];
  expect(newestLivePages(pages).map((page) => page.name)).toEqual(["b", "d", "c"]);
});
