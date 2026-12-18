// Worker: makes the thumbnail of a picture off the main thread, so a Retina screenshot never blocks typing or
// scrolling while it is decoded. Messages: `{ id, file }` in, `{ id, blob }` out (`blob` is `null` on a failure).
import { renderThumbnail } from "./thumbnail-render";

interface Scope {
  addEventListener(type: "message", listener: (event: MessageEvent) => void): void;
  postMessage(message: { id: number; blob: Blob | null }): void;
}

function isScope(value: unknown): value is Scope {
  return typeof value === "object" && value !== null && "addEventListener" in value && "postMessage" in value;
}

const scope = globalThis;
if (isScope(scope)) {
  scope.addEventListener("message", (event) => {
    const { id, file } = event.data ?? {};
    if (typeof id !== "number" || !(file instanceof Blob)) return;
    renderThumbnail(file).then(
      (blob) => scope.postMessage({ id, blob }),
      () => scope.postMessage({ id, blob: null }),
    );
  });
}
