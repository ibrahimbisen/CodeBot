// Tints a plush body on a worker thread: the main thread only gets the finished picture.
interface TintRequest {
  id: number;
  url: string;
  lut: Uint8ClampedArray;
}

addEventListener("message", (event: MessageEvent<TintRequest>) => {
  const { id, url, lut } = event.data;
  tint(url, lut).then(
    (blob) => postMessage({ id, blob }),
    (error: unknown) => postMessage({ id, error: String(error) }),
  );
});

async function tint(url: string, lut: Uint8ClampedArray): Promise<Blob> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`plush tint: ${response.status} ${url}`);
  const bitmap = await createImageBitmap(await response.blob());
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (!context) throw new Error("plush tint: no 2d context");
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  const image = context.getImageData(0, 0, canvas.width, canvas.height);
  const data = image.data;
  for (let index = 0; index < data.length; index += 4) {
    const at = (data[index] ?? 0) * 3;
    data[index] = lut[at] ?? 0;
    data[index + 1] = lut[at + 1] ?? 0;
    data[index + 2] = lut[at + 2] ?? 0;
  }
  context.putImageData(image, 0, 0);
  return canvas.convertToBlob({ type: "image/webp", quality: 0.92 });
}
