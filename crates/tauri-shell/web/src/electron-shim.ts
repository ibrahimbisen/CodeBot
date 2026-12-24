// Replaces the `electron` module for src/preload/index.ts when it is bundled for Tauri.
// ipcRenderer.invoke -> Tauri command `ipc_invoke` (rejections shaped like Electron's), except `velm:save-file`, whose
// bytes go to the command `velm_save_file` as a raw body, and big imports (`agent:import-attachments`,
// `agent:import-attachment-data`), whose bytes go to the command `attachment_import_data` as a raw body;
// ipcRenderer.on -> Tauri event `codebot://ipc`, for this window only (tauri-global.ts), except
// `browser:live-view-event`, which comes on the page's own channel (browser-live-view.ts).
// Bytes: a `Uint8Array` in the arguments goes as `{"$bytes": base64}`, and that form in an answer or an event comes back
// as a `Uint8Array` (ipc-bytes.ts), as Electron's structured clone keeps them.
// contextBridge.exposeInMainWorld -> plain window assignment (Tauri has no context isolation).
// webUtils.getPathForFile -> path recorded from Tauri drag-drop events (see drop-paths.ts), "" otherwise.
// This is the shell-agnostic helper: the preload calls webUtils (Electron: native; Tauri: this table).

import { isVelmFileSaved, isVelmSaveFileInput, type VelmFileSaved } from "../../../../packages/contracts/src/ipc-velm";
import { isDynamicRecord } from "../../../../packages/contracts/src/runtime-values";
import { LIVE_VIEW_EVENT, liveViewChannel, START_LIVE_VIEW } from "./browser-live-view";
import { droppedPaths } from "./drop-paths";
import { EventChangeError, KeptEvents } from "./event-changes";
import { decodeBytes, encodeBytes, type IpcValue } from "./ipc-bytes";
import { type TauriGlobal, webviewLabel } from "./tauri-global";

function tauri(): TauriGlobal {
  const value = window.__TAURI__;
  if (!value) throw new Error("Tauri global is missing (set app.withGlobalTauri).");
  return value;
}

type Listener = (event: unknown, value: unknown) => void;
const listeners = new Map<string, Set<Listener>>();
let subscribed = false;

function ipcEvent(payload: unknown): { channel: string; value: unknown } | null {
  if (!isDynamicRecord(payload) || typeof payload.channel !== "string") return null;
  return { channel: payload.channel, value: payload.value };
}

function report(error: unknown): void {
  queueMicrotask(() => {
    throw error;
  });
}

function deliver(event: { payload: unknown }): void {
  const message = ipcEvent(event.payload);
  if (!message) return;
  send(message.channel, decodeBytes(message.value));
}

function send(channel: string, value: IpcValue): void {
  for (const listener of listeners.get(channel) ?? []) {
    try {
      listener({}, value);
    } catch (error) {
      report(error);
    }
  }
}

/** The browser's live view comes on this page's own channel (browser-live-view.ts), its frames as bytes. */
const openLiveView = liveViewChannel();
function liveView(): Promise<void> {
  return openLiveView(tauri(), (value) => deliver({ payload: { channel: LIVE_VIEW_EVENT, value } }));
}

/**
 * One listener per page, with this webview's label as its target: it gets the events the shell sends to every window
 * and the events it sends to this window only (Velm's go to the main window, `velm::main_window_only` in the shell),
 * never the events of another window. Without the label the shim does not listen at all.
 */
function ensureSubscribed(): void {
  if (subscribed) return;
  const events = tauri().event;
  const label = webviewLabel();
  if (!label) throw new Error("Tauri webview label is missing (window.__TAURI_INTERNALS__.metadata).");
  subscribed = true;
  void events.listen("codebot://ipc", deliver, { target: label });
  openEventChannel();
}

const EVENT_RETRY_MS = 250;
const EVENT_ANSWER_MS = 30_000;

function openEventChannel(): void {
  const { Channel, invoke } = tauri().core;
  if (!Channel) return;
  let delivered = 0;
  let whole = false;
  const kept = new KeptEvents();
  const deliverItem = (event: unknown): void => {
    const repeated = kept.read(event);
    if (repeated) send(repeated.channel, repeated.value);
    else deliver({ payload: event });
  };
  const read = (): void => {
    const noAnswer = setTimeout(read, EVENT_ANSWER_MS);
    const asked = whole;
    invoke("app_events_read", asked ? { after: delivered, whole: true } : { after: delivered })
      .then((answer) => {
        if (!Array.isArray(answer)) throw new Error("The app events answer is invalid.");
        if (asked) whole = false;
        clearTimeout(noAnswer);
        for (const item of answer) {
          if (!isDynamicRecord(item) || typeof item.sequence !== "number" || item.sequence <= delivered) continue;
          delivered = item.sequence;
          try {
            deliverItem(item.event);
          } catch (error) {
            if (error instanceof EventChangeError) whole = true;
            report(error);
          }
        }
        if (answer.length > 0 || whole) read();
      })
      .catch(() => {
        clearTimeout(noAnswer);
        setTimeout(read, EVENT_RETRY_MS);
      });
  };
  const channel = new Channel();
  channel.onmessage = read;
  void invoke("app_events", { channel }).catch(() => undefined);
}

/** The channel whose payload carries a file's bytes (`IPC_ENDPOINTS.velm.saveFile`). */
const VELM_SAVE_FILE = "velm:save-file";

/**
 * `velm:save-file` goes to the shell command `velm_save_file` (src/velm_save.rs) with the bytes as the raw body of the
 * request, and the file name (percent-encoded: header values are ASCII) and MIME type in headers: JSON would make the
 * bytes (up to 512 MiB) an array of numbers. The input is checked here with the contract's own rule, because a header
 * value that `fetch` refuses would move every later call of the page to Tauri's slower fallback IPC. The shell checks
 * everything again.
 */
async function invokeVelmSaveFile(input: unknown): Promise<VelmFileSaved> {
  const invalid = new Error("Velm file to save is invalid.");
  if (!isVelmSaveFileInput(input)) throw invalid;
  let name: string;
  try {
    name = encodeURIComponent(input.name);
  } catch {
    throw invalid;
  }
  const answer = await tauri().core.invoke("velm_save_file", input.bytes, {
    headers: { "x-velm-name": name, "x-velm-mime": input.mime },
  });
  if (!isVelmFileSaved(answer)) throw new Error("Velm save answer is invalid.");
  return answer;
}

/**
 * The app calls that carry the bytes of files: pasted and picked files of the composer
 * (`IPC_ENDPOINTS.attachmentImports.importAttachments`), and the files of other places
 * (`IPC_ENDPOINTS.agentAttachments.importAttachmentData`).
 */
const IMPORT_ATTACHMENTS = "agent:import-attachments";
const IMPORT_ATTACHMENT_DATA = "agent:import-attachment-data";
/**
 * Imports whose files hold more bytes than this go to the shell command `attachment_import_data`
 * (src/attachment_import.rs, `THRESHOLD_BYTES`): every app call reaches the core as one JSON frame, and bytes travel in
 * it as base64, which is slow for a big file. Smaller imports stay one app call as before.
 */
export const BIG_IMPORT_BYTES = 8 * 1024 * 1024;

interface ImportFile {
  name: string;
  mimeType: string;
  bytes: Uint8Array;
}

interface BigImport {
  serverId: string;
  files: ImportFile[];
  requestId?: string;
}

/** The files of an import call: `[{name, mimeType, bytes}]`, or `{paths: [], data: [...], requestId}`. */
function importCall(channel: string, payload: unknown): { data: unknown; requestId?: string } | null {
  if (channel === IMPORT_ATTACHMENT_DATA) return { data: payload };
  if (channel !== IMPORT_ATTACHMENTS || !isDynamicRecord(payload)) return null;
  if (!Array.isArray(payload.paths) || payload.paths.length > 0) return null;
  return typeof payload.requestId === "string"
    ? { data: payload.data, requestId: payload.requestId }
    : { data: payload.data };
}

/** An import call with more than [`BIG_IMPORT_BYTES`] of bytes; else `null`. */
function bigImport(channel: string, input: unknown): BigImport | null {
  if (!isDynamicRecord(input) || typeof input.serverId !== "string") return null;
  const call = importCall(channel, input.payload);
  if (!call || !Array.isArray(call.data)) return null;
  const data: readonly unknown[] = call.data;
  const files: ImportFile[] = [];
  for (const item of data) {
    if (
      !isDynamicRecord(item) ||
      typeof item.name !== "string" ||
      typeof item.mimeType !== "string" ||
      !(item.bytes instanceof Uint8Array)
    )
      return null;
    files.push({ name: item.name, mimeType: item.mimeType, bytes: item.bytes });
  }
  const total = files.reduce((sum, file) => sum + file.bytes.length, 0);
  if (total <= BIG_IMPORT_BYTES) return null;
  return { serverId: input.serverId, files, ...(call.requestId === undefined ? {} : { requestId: call.requestId }) };
}

/** The files' bytes one after the other (the bytes of a single file as they are, without a copy). */
function importBody(files: readonly ImportFile[]): Uint8Array {
  const [first] = files;
  if (first && files.length === 1) return first.bytes;
  const body = new Uint8Array(files.reduce((sum, file) => sum + file.bytes.length, 0));
  let offset = 0;
  for (const file of files) {
    body.set(file.bytes, offset);
    offset += file.bytes.length;
  }
  return body;
}

/**
 * A big import as the raw body of `attachment_import_data`: the bytes of the files, and the list of the files (name,
 * MIME type, size) with the server and the request id as percent-encoded JSON in the header `x-codebot-import`. The
 * shell checks everything again and answers the core's `DraftAttachment[]`.
 */
async function invokeBigImport(input: BigImport): Promise<IpcValue> {
  const list = {
    serverId: input.serverId,
    files: input.files.map((file) => ({ name: file.name, mimeType: file.mimeType, size: file.bytes.length })),
    ...(input.requestId === undefined ? {} : { requestId: input.requestId }),
  };
  let header: string;
  try {
    header = encodeURIComponent(JSON.stringify(list));
  } catch {
    throw new Error("Invalid attachment data.");
  }
  const answer = await tauri().core.invoke("attachment_import_data", importBody(input.files), {
    headers: { "x-codebot-import": header },
  });
  return decodeBytes(answer);
}

/**
 * The name at the start of the shell's text: an error with a reference (`contract::rejection` in the shell), or one of
 * Electron's runtime errors (`RUNTIME_ERRORS` of `src/main/trusted-ipc.ts`, which keep their name: `TypeError` of
 * `new URL` in the browser channels and `app:open-url`, or an error with `data.errorName`).
 */
const REFERENCE_CARRIER = /^(?:Error\[ref:[^\]\s]{1,64}\]|TypeError|SyntaxError|ReferenceError|RangeError): /u;

/**
 * The rejection Electron gives for a failed `ipcRenderer.invoke`: an `Error` whose text carries the channel and the
 * handler's error as `<name>: <message>`. Tauri rejects with the plain string the command returned; renderer code reads
 * `error.message` and strips this prefix (packages/user-errors MESSAGE_PREFIX), so the shim gives the same shape. The
 * shell sends an error with a reference as `Error[ref:<reference>]: <message>` (Electron's `withReference` name), so
 * that text keeps its own name; every other text gets the name `Error`.
 */
export function remoteMethodError(channel: string, error: unknown): Error {
  const message =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : (JSON.stringify(error) ?? String(error));
  const text = REFERENCE_CARRIER.test(message) ? message : `Error: ${message}`;
  return new Error(`Error invoking remote method '${channel}': ${text}`);
}

const GRANT_FILE = "app:grant-file";

export const ipcRenderer = {
  invoke(channel: string, ...args: unknown[]): Promise<unknown> {
    if (channel === GRANT_FILE) return Promise.resolve(args[0]);
    const send = (): Promise<IpcValue> =>
      tauri()
        .core.invoke("ipc_invoke", { channel, args: encodeBytes(args) })
        .then(decodeBytes);
    const big = bigImport(channel, args[0]);
    const call =
      channel === VELM_SAVE_FILE
        ? invokeVelmSaveFile(args[0])
        : big
          ? invokeBigImport(big)
          : channel === START_LIVE_VIEW
            ? liveView().then(send)
            : send();
    return call.catch((error: unknown) => {
      throw remoteMethodError(channel, error);
    });
  },
  on(channel: string, listener: Listener): void {
    ensureSubscribed();
    if (channel === LIVE_VIEW_EVENT) void liveView();
    const set = listeners.get(channel) ?? new Set<Listener>();
    listeners.set(channel, set);
    set.add(listener);
  },
  removeListener(channel: string, listener: Listener): void {
    listeners.get(channel)?.delete(listener);
  },
};

export const contextBridge = {
  exposeInMainWorld(name: string, api: unknown): void {
    Object.assign(window, { [name]: api });
  },
};

export const webUtils = {
  getPathForFile(file: File): string {
    return droppedPaths.get(file) ?? "";
  },
};
