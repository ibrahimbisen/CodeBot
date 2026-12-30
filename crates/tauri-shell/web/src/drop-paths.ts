// Dropped-file paths for the Tauri shell. The renderer needs absolute paths (Electron: `webUtils.getPathForFile`).
// WKWebView and WebView2 give `File` objects no path, and with Tauri's native drag-drop on the HTML5 file drag
// events never fire. So: listen to Tauri's `tauri://drag-enter`, `-over`, `-leave` and `-drop` (absolute paths +
// position), build one `File` per path, and replay the drag as synthetic HTML5 `dragenter` / `dragover` / `dragleave`
// / `drop` events at that point, so drop overlays show while the files hover and the drop lands where they show. The
// files are empty while they hover; at the drop the shell gives their content (`shell_drop_read`). The preload calls
// `webUtils.getPathForFile(file)` (electron-shim.ts) and gets the file id of the drop from this table (W-17: an opaque
// `obc-file:` id from the shell, not the path).
// Tauri sends a drag to the window it happens in; the listeners have this webview's label as their target, so a drag
// over another window never lands here (tauri-global.ts). WKWebView and WebKitGTK give the position in CSS pixels,
// WebView2 in device pixels. Before the drop, the shell tells folders from files (`shell_drop_entries`), and
// `webkitGetAsEntry()` of a dropped item answers with that, as it does in Electron.

import { attachmentMimeTypeForName } from "../../../../packages/contracts/src/attachment-files";
import { isDynamicRecord } from "../../../../packages/contracts/src/runtime-values";
import { webviewLabel } from "./tauri-global";
import { isWebKitEngine } from "./webkit-engine";

/** The drag data type with the real paths of a native drop, for a terminal. */
const PATHS_TYPE = "application/x-codebot-paths";
const EARLY_BYTES = 32 * 1024 * 1024;
const EARLY_WAIT_MS = 2000;
export const droppedPaths = new WeakMap<File, string>();
export const droppedFolders = new WeakMap<File, boolean>();

interface DragPoint {
  x: number;
  y: number;
}

interface DropPayload extends DragPoint {
  paths: string[];
}

interface DroppedEntry {
  folder: boolean;
  size: number | null;
}

interface DragSession {
  paths: string[];
  transfer: DataTransfer;
  target: Element;
}

function pointOf(position: unknown): DragPoint {
  const point = isDynamicRecord(position) ? position : {};
  const coordinate = (n: unknown) => (typeof n === "number" && Number.isFinite(n) ? n : 0);
  return { x: coordinate(point.x), y: coordinate(point.y) };
}

/** Tauri's `tauri://drag-enter` / `tauri://drag-drop` payload (`{paths, position: {x, y}}`), or `null` without paths. */
export function dropPayload(value: unknown): DropPayload | null {
  if (!isDynamicRecord(value) || !Array.isArray(value.paths)) return null;
  const paths = value.paths.filter((path): path is string => typeof path === "string" && path.length > 0);
  if (paths.length === 0) return null;
  return { paths, ...pointOf(value.position) };
}

export function dragPoint(value: unknown): DragPoint | null {
  if (!isDynamicRecord(value) || !isDynamicRecord(value.position)) return null;
  return pointOf(value.position);
}

export function dragPointScale(
  userAgent: string = navigator.userAgent,
  ratio: number = window.devicePixelRatio,
): number {
  if (isWebKitEngine(userAgent)) return 1;
  return Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
}

function baseName(path: string): string {
  return path.split(/[\\/]/u).filter(Boolean).pop() ?? path;
}

export function filesForPaths(paths: readonly string[]): File[] {
  return paths.map((path) => new File([], baseName(path)));
}

function transferFor(files: readonly File[], paths: readonly string[]): DataTransfer {
  const transfer = new DataTransfer();
  transfer.setData(PATHS_TYPE, JSON.stringify(paths));
  for (const file of files) transfer.items.add(file);
  return transfer;
}

/** W-17: `shell_drop_mint`'s answer (one file id per path), or `null` when it is not that. */
export function fileIds(value: unknown, count: number): string[] | null {
  if (!Array.isArray(value) || value.length !== count) return null;
  const ids = value.filter((id): id is string => typeof id === "string" && id.startsWith("obc-file:"));
  return ids.length === count ? ids : null;
}

export function droppedEntries(value: unknown, count: number): DroppedEntry[] | null {
  if (!Array.isArray(value) || value.length !== count) return null;
  const entries = value.flatMap((entry) =>
    isDynamicRecord(entry) && typeof entry.folder === "boolean"
      ? [{ folder: entry.folder, size: typeof entry.size === "number" ? entry.size : null }]
      : [],
  );
  return entries.length === count ? entries : null;
}

export async function droppedFile(
  path: string,
  entry: DroppedEntry | undefined,
  early: boolean,
  read: (path: string) => Promise<ArrayBuffer>,
): Promise<File> {
  const name = baseName(path);
  if (entry?.folder) return new File([], name);
  const type = attachmentMimeTypeForName(name);
  if (entry?.size === 0) return new File([], name, { type });
  const started = early ? read(path) : null;
  const bytes =
    started &&
    (await Promise.race([
      started.catch(() => null),
      new Promise<null>((resolve) => setTimeout(resolve, EARLY_WAIT_MS, null)),
    ]));
  if (bytes) return new File([bytes], name, { type });
  const late = () => started ?? read(path);
  return Object.defineProperties(new File([], name, { type }), {
    size: { value: entry?.size ?? 0 },
    arrayBuffer: { value: late },
    text: { value: async () => new TextDecoder().decode(await late()) },
  });
}

function droppedEntry(file: File, folder: boolean) {
  return {
    name: file.name,
    fullPath: `/${file.name}`,
    isFile: !folder,
    isDirectory: folder,
    filesystem: null,
    getParent: () => undefined,
  };
}

function answerFolderEntries(): void {
  const original = DataTransferItem.prototype.webkitGetAsEntry;
  Object.defineProperty(DataTransferItem.prototype, "webkitGetAsEntry", {
    configurable: true,
    writable: true,
    value(this: DataTransferItem) {
      const file = this.kind === "file" ? this.getAsFile() : null;
      const folder = file ? droppedFolders.get(file) : undefined;
      return file && folder !== undefined ? droppedEntry(file, folder) : original.call(this);
    },
  });
}

function samePaths(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((path, index) => path === b[index]);
}

export function dispatchDrag(
  type: string,
  target: Element,
  transfer: DataTransfer,
  at: DragPoint,
  related: Element | null,
): boolean {
  return target.dispatchEvent(
    new DragEvent(type, {
      bubbles: true,
      cancelable: type !== "dragleave" && type !== "dragend",
      composed: true,
      dataTransfer: transfer,
      clientX: at.x,
      clientY: at.y,
      relatedTarget: related,
    }),
  );
}

export function installDropPaths(): void {
  const tauri = window.__TAURI__;
  const label = webviewLabel();
  if (!tauri || !label) return;
  const scale = dragPointScale();
  if (typeof DataTransferItem === "function") answerFolderEntries();
  let session: DragSession | null = null;
  const inPage = (at: DragPoint): DragPoint => ({ x: at.x / scale, y: at.y / scale });
  const hit = (at: DragPoint): Element => document.elementFromPoint(at.x, at.y) ?? document.body;
  const move = (current: DragSession, at: DragPoint): void => {
    const target = hit(at);
    if (target !== current.target) {
      dispatchDrag("dragenter", target, current.transfer, at, current.target);
      dispatchDrag("dragleave", current.target, current.transfer, at, target);
      current.target = target;
    }
    dispatchDrag("dragover", target, current.transfer, at, null);
  };
  const enter = (paths: string[], at: DragPoint, transfer: DataTransfer): DragSession => {
    const target = hit(at);
    dispatchDrag("dragenter", target, transfer, at, null);
    dispatchDrag("dragover", target, transfer, at, null);
    return { paths, transfer, target };
  };
  const end = (): void => {
    if (session) dispatchDrag("dragleave", session.target, session.transfer, { x: 0, y: 0 }, null);
    session = null;
  };
  const read = async (path: string): Promise<ArrayBuffer> => {
    const bytes = await tauri.core.invoke("shell_drop_read", { path });
    if (!(bytes instanceof ArrayBuffer)) throw new Error("The shell gave no content for the dropped file.");
    return bytes;
  };
  // W-17: after the drop the shell gives a file id for each dropped path (only for the paths of the last drop on this
  // window); the preload's `getPathForFile` answers with that id, never with the path, and the main side takes only ids.
  const droppedFiles = async (paths: string[]): Promise<File[]> => {
    const [minted, found] = await Promise.all(
      ["shell_drop_mint", "shell_drop_entries"].map((command) =>
        tauri.core.invoke(command, { paths }).catch(() => null),
      ),
    );
    const ids = fileIds(minted, paths.length);
    const entries = droppedEntries(found, paths.length);
    let room = EARLY_BYTES;
    return Promise.all(
      paths.map(async (path, index) => {
        const entry = entries?.[index];
        const size = entry?.size ?? Number.POSITIVE_INFINITY;
        const early = size <= room;
        if (early) room -= size;
        const file = await droppedFile(path, entry, early, read);
        const id = ids?.[index];
        if (id) droppedPaths.set(file, id);
        if (entry) droppedFolders.set(file, entry.folder);
        return file;
      }),
    );
  };
  // Tauri sends the drag events with `emit_to_window` (a window's own web view) or `emit_to_webview` (a child web
  // view). Both match only `Window`, `Webview` or `WebviewWindow` targets; a bare label (`AnyLabel`) never gets them.
  // `WebviewWindow` matches both, and only this page's own drags.
  const target = { kind: "WebviewWindow" as const, label };
  const on = (name: string, handle: (payload: unknown) => void) =>
    void tauri.event.listen(name, (event) => handle(event.payload), { target });

  on("tauri://drag-enter", (payload) => {
    end();
    const drag = dropPayload(payload);
    if (drag) session = enter(drag.paths, inPage(drag), transferFor(filesForPaths(drag.paths), drag.paths));
  });
  on("tauri://drag-over", (payload) => {
    const at = dragPoint(payload);
    if (session && at) move(session, inPage(at));
  });
  on("tauri://drag-leave", end);
  on("tauri://drag-drop", (payload) => {
    const drop = dropPayload(payload);
    if (!drop) {
      end();
      return;
    }
    const at = inPage(drop);
    const previous = session;
    session = null;
    const kept = previous && samePaths(previous.paths, drop.paths) ? previous : null;
    if (previous && !kept) dispatchDrag("dragleave", previous.target, previous.transfer, at, null);
    void droppedFiles(drop.paths).then((files) => {
      const transfer = transferFor(files, drop.paths);
      const current = kept ? { ...kept, transfer } : enter(drop.paths, at, transfer);
      if (kept) move(current, at);
      dispatchDrag("drop", current.target, transfer, at, null);
    });
  });
}
