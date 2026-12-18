// The small picture of a file: decoded and resized by the web view (`createImageBitmap` with a resize), drawn on an
// `OffscreenCanvas` and written as a PNG. It works in a page and in a worker.

/** The width of a thumbnail in pixels: 3 times the chip, for a sharp picture on a Retina screen. */
export const THUMBNAIL_WIDTH = 192;

export async function renderThumbnail(file: Blob): Promise<Blob | null> {
  if (typeof createImageBitmap !== "function" || typeof OffscreenCanvas !== "function") return null;
  const bitmap = await createImageBitmap(file, { resizeWidth: THUMBNAIL_WIDTH, resizeQuality: "medium" });
  try {
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const context = canvas.getContext("2d");
    if (!context) return null;
    context.drawImage(bitmap, 0, 0);
    return await canvas.convertToBlob({ type: "image/png" });
  } finally {
    bitmap.close();
  }
}
