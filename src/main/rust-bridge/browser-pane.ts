// The live pane of a tab whose page lives in the Rust browser host (`CODEBOT_RUST_BROWSER_PAGES`, off by default).
//
// The browser panel already has a live view (BrowserLiveView in packages/ui: a canvas that draws frames and sends
// pointer/key/paste/copy/dialog input, plus `startLiveView`/`stopLiveView`/`sendLiveViewInput`/`onLiveViewEvent`).
// Today only a remote server feeds it (BrowserViewClient). This module feeds it from the host's screencast instead:
//   host `screencast.frame` -> `BrowserLiveViewEvent` frame (latest frame wins, at most `maxInFlight` unacknowledged),
//   `BrowserViewInput` -> host `paneInput` (pointer coordinates are fractions of the frame; the host takes page CSS pixels,
//   and the frame size the host reports is the CSS viewport, so css = fraction * frame size),
//   panel size (BrowserHost bounds) -> host `setViewport` with the display scale factor, screencast sized to match.
// The host acknowledges the CDP frames itself (screencast.rs), so a slow renderer never stalls Chrome; the renderer ack
// only limits what is sent over IPC. The screencast runs only while the pane is wanted AND the tab is shown.
import { randomUUID } from "node:crypto";
import type { BrowserLiveViewEvent } from "@codebot/contracts/ipc";
import {
  BROWSER_VIEW_MAX_CLIPBOARD_TEXT,
  type BrowserViewInput,
} from "@codebot/contracts/team-protocol/browser-view-v1";
import { Effect } from "effect";
import type { BrowserHostEvent, BrowserPaneInput, RustBrowserHost } from "./browser";
import { type LiveViewDrop, MAX_DROPPED_FILES } from "./browser-drop";

export type PaneHostPort = Pick<
  RustBrowserHost,
  | "screencastStart"
  | "screencastStop"
  | "setViewport"
  | "paneInput"
  | "selectionText"
  | "handleDialog"
  | "evaluate"
  | "uploadFiles"
>;

/** What a page asks for when the person clicks a file input (the app's file picker answers). */
interface FileChoice {
  multiple: boolean;
  accept: string;
}

/** Panel size in CSS pixels of the window and the display scale factor. */
export interface PaneGeometry {
  width: number;
  height: number;
  scale: number;
}

/** What BrowserHost tells the pane about the panel (structural twin of `RustPaneControl` in browser-rust-pages.ts). */
interface PaneShowControl {
  /** The hosted tab now shown in the panel with this size; `null` = no hosted tab is shown. */
  show(tabId: string | null, geometry?: PaneGeometry, protectedReason?: string): void;
}

export interface HostedViewOptions {
  host: PaneHostPort;
  /** TS tab id -> host tab id (RustTabSignals.hostTabId). */
  hostTabId(tabId: string): string | undefined;
  /** Send an event to the renderer window `owner`. */
  emit(event: BrowserLiveViewEvent, owner: number): void;
  /** The person used the pane (a click or a key): lets BrowserHost note the tab as used. */
  onUserInput?(tabId: string): void;
  /** A page dialog's text before it is shown (BrowserHost `dialogText`: card numbers and secrets hidden, as in Electron). */
  dialogText?(tabId: string, text: string): string;
  onError?(what: string, error: unknown): void;
  /**
   * The app's file picker. A click on a file input (or a label of one) opens it instead of the page's own chooser, and the
   * chosen paths go to the input through the host's `uploadFiles`. Null: the person cancelled. Absent: clicks go to the page.
   */
  pickFiles?: ((choice: FileChoice, owner: number) => Promise<string[] | null>) | undefined;
  /** Frames sent to the renderer and not yet acknowledged (default 3). */
  maxInFlight?: number;
  /** Wait after a size change before the viewport follows (default 80 ms). */
  resizeDelayMs?: number;
  /**
   * A start or a size change that brings no frame within this time restarts the screencast (up to 3 times). Chrome sends
   * nothing for a static page, and the host drops a frame that arrives before it marks the pane as started (default 400
   * ms; 0 = off).
   */
  frameWatchMs?: number;
}

interface PaneView {
  tabId: string;
  hostTabId: string;
  owner: number;
  running: boolean;
  /** Size the running screencast was started for. */
  started: PaneGeometry | null;
  /** Sizes of the frames in flight, by our own sequence number. */
  frames: Map<number, { width: number; height: number }>;
  lastFrame: { width: number; height: number } | null;
  inFlight: Set<number>;
  pending: { image: Uint8Array; width: number; height: number } | null;
  /** Frames of this tab the host sent since the pane started (also those held back). */
  rawFrames: number;
  watch: ReturnType<typeof setTimeout> | undefined;
  inputQueue: BrowserPaneInput[];
  inputBusy: boolean;
  /** A click on a file input was answered by the picker: its button release is not sent to the page. */
  swallowUp: boolean;
  dialogId: string | null;
  dialogAnswered: boolean;
  dialogSeq: number;
}

const MIN_CSS = 100;
const MAX_CSS = 4_000;
const MAX_FRAME_PIXELS = { width: 2_560, height: 1_600 };
const DEFAULT_GEOMETRY: PaneGeometry = { width: 1_280, height: 800, scale: 1 };
const MAX_REMEMBERED_FRAMES = 64;

export function clampGeometry(geometry: PaneGeometry): PaneGeometry {
  const bound = (value: number) =>
    Math.min(MAX_CSS, Math.max(MIN_CSS, Math.round(Number.isFinite(value) ? value : MIN_CSS)));
  const scale = Number.isFinite(geometry.scale) ? Math.min(3, Math.max(1, geometry.scale)) : 1;
  return { width: bound(geometry.width), height: bound(geometry.height), scale };
}

/** Screencast box for a viewport: the frame in device pixels, capped. */
export function screencastBox(geometry: PaneGeometry): { maxWidth: number; maxHeight: number } {
  return {
    maxWidth: Math.min(MAX_FRAME_PIXELS.width, Math.round(geometry.width * geometry.scale)),
    maxHeight: Math.min(MAX_FRAME_PIXELS.height, Math.round(geometry.height * geometry.scale)),
  };
}

function sameGeometry(a: PaneGeometry | null, b: PaneGeometry | null): boolean {
  return a !== null && b !== null && a.width === b.width && a.height === b.height && a.scale === b.scale;
}

/** `BrowserViewInput` of a pointer/key/paste/cut -> the host's pane input. `frame` = size of the frame the person saw. */
export function paneInputFor(
  input: BrowserViewInput,
  frame: { width: number; height: number } | null,
): BrowserPaneInput | null {
  switch (input.type) {
    case "pointer": {
      if (!frame) return null;
      return {
        type: "pointer",
        action: input.action,
        x: input.x * frame.width,
        y: input.y * frame.height,
        button: input.button,
        clickCount: input.clickCount,
        deltaX: input.deltaX,
        deltaY: input.deltaY,
        modifiers: input.modifiers,
      };
    }
    case "key":
      return {
        type: "key",
        action: input.action,
        key: input.key,
        code: input.code,
        text: input.text,
        modifiers: input.modifiers,
      };
    case "paste":
      return { type: "paste", text: input.text };
    case "cut":
      return { type: "cut", text: input.text };
    case "ime":
      return {
        type: "ime",
        text: input.text,
        ...(input.selectionStart === undefined ? {} : { selectionStart: input.selectionStart }),
        ...(input.selectionEnd === undefined ? {} : { selectionEnd: input.selectionEnd }),
        ...(input.commit === undefined ? {} : { commit: input.commit }),
      };
    default:
      return null;
  }
}

const UPLOAD_MARK = "data-codebot-upload";

/**
 * Page script: the element at this point that takes files. A file input (or the input a label points to) gives its
 * choice; with `anyElement` any other element there is returned as well (it may open a chooser when clicked). The element
 * gets a temporary attribute so the host can name it with a css target; `uploadFiles` takes elements, not points.
 */
function uploadTargetProbe(x: number, y: number, mark: string, anyElement: boolean): string {
  return `(() => {
    const element = document.elementFromPoint(${JSON.stringify(x)}, ${JSON.stringify(y)});
    if (!element) return null;
    const control = element.closest('input[type=file]') || element.closest('label')?.control;
    const input = control instanceof HTMLInputElement && control.type === 'file' && !control.disabled ? control : null;
    const target = input || (${JSON.stringify(anyElement)} ? element : null);
    if (!target) return null;
    document.querySelectorAll('[${UPLOAD_MARK}]').forEach((old) => old.removeAttribute('${UPLOAD_MARK}'));
    target.setAttribute('${UPLOAD_MARK}', ${JSON.stringify(mark)});
    return { multiple: input ? input.multiple : true, accept: input ? input.accept : '', input: input !== null };
  })()`;
}

function isUploadProbe(value: unknown): value is FileChoice & { input: boolean } {
  return isFileChoice(value) && "input" in value && typeof value.input === "boolean";
}

function isFileChoice(value: unknown): value is FileChoice {
  return (
    typeof value === "object" &&
    value !== null &&
    "multiple" in value &&
    typeof value.multiple === "boolean" &&
    "accept" in value &&
    typeof value.accept === "string"
  );
}

function userAction(input: BrowserViewInput): boolean {
  return (
    input.type === "key" ||
    input.type === "ime" ||
    (input.type === "pointer" && (input.action === "down" || input.action === "up"))
  );
}

export class RustHostedView implements PaneShowControl {
  readonly #options: HostedViewOptions;
  #view: PaneView | null = null;
  #shown: { tabId: string; geometry: PaneGeometry } | null = null;
  #chain: Promise<void> = Promise.resolve();
  #sequence = 0;
  #timer: ReturnType<typeof setTimeout> | undefined;

  constructor(options: HostedViewOptions) {
    this.#options = options;
  }

  /** True when the host holds this tab's page: the pane (not the Electron view) shows it. */
  hosts(tabId: string): boolean {
    return this.#options.hostTabId(tabId) !== undefined;
  }

  /** Resolves when the host calls queued so far are done (tests, shutdown). */
  settled(): Promise<void> {
    return this.#chain;
  }

  /** The pane of this tab is wanted by a window (it may not run yet: it runs once the tab is shown). */
  active(): boolean {
    return this.#view !== null;
  }

  activeTabId(): string | null {
    return this.#view?.tabId ?? null;
  }

  async start(tabId: string, owner: number): Promise<void> {
    const hostTabId = this.#options.hostTabId(tabId);
    if (hostTabId === undefined) throw new Error("This tab is not shown by the Rust browser.");
    await this.stop();
    this.#view = {
      tabId,
      hostTabId,
      owner,
      running: false,
      started: null,
      frames: new Map(),
      lastFrame: null,
      inFlight: new Set(),
      pending: null,
      rawFrames: 0,
      watch: undefined,
      inputQueue: [],
      inputBusy: false,
      swallowUp: false,
      dialogId: null,
      dialogAnswered: false,
      dialogSeq: 0,
    };
    await this.#sync(false);
  }

  /** Stops the pane (of `owner` when given). */
  async stop(owner?: number): Promise<void> {
    const view = this.#view;
    if (!view || (owner !== undefined && view.owner !== owner)) return;
    this.#view = null;
    clearTimeout(this.#timer);
    clearTimeout(view.watch);
    await this.#enqueue(async () => {
      if (view.running) await this.#options.host.screencastStop(view.hostTabId).catch(() => undefined);
      view.running = false;
    });
  }

  /** BrowserHost: the tab shown in the panel (or none) and the panel size. Debounced for size changes. */
  show(tabId: string | null, geometry?: PaneGeometry, protectedReason?: string): void {
    const next = tabId !== null && geometry ? { tabId, geometry: clampGeometry(geometry) } : null;
    const previous = this.#shown;
    this.#shown = next;
    const reason = next ? protectedReason : undefined;
    const view = this.#view;
    if (view && reason !== undefined && next?.tabId === view.tabId) {
      this.#view = null;
      this.#options.emit({ type: "stopped", tabId: view.tabId, reason }, view.owner);
      void this.#enqueue(async () => {
        if (view.running) await this.#options.host.screencastStop(view.hostTabId).catch(() => undefined);
        view.running = false;
      });
      return;
    }
    const resized = previous && next && previous.tabId === next.tabId;
    clearTimeout(this.#timer);
    if (resized && this.#view?.running) {
      this.#timer = setTimeout(() => void this.#sync(true), this.#options.resizeDelayMs ?? 80);
    } else void this.#sync(true);
  }

  /** Host events: frames and dialogs of the running pane. */
  handleHostEvent(event: BrowserHostEvent): void {
    const view = this.#view;
    if (!view) return;
    if (event.kind === "screencast.frame") {
      if (event.tabId !== view.hostTabId || !view.running) return;
      view.rawFrames += 1;
      this.#frame(view, event.data, event.width, event.height);
    } else if (event.kind === "dialog.opened") {
      if (event.tabId !== view.hostTabId) return;
      view.dialogSeq += 1;
      view.dialogAnswered = false;
      view.dialogId = `${view.hostTabId}-${view.dialogSeq}`;
      this.#options.emit(
        {
          type: "dialog",
          tabId: view.tabId,
          dialog: {
            id: view.dialogId,
            type: event.type === "alert" ? "alert" : "confirm",
            message: this.#options.dialogText?.(view.tabId, event.message) ?? event.message.slice(0, 2_000),
          },
        },
        view.owner,
      );
    } else if (event.kind === "dialog.closed") {
      if (event.tabId !== view.hostTabId || view.dialogId === null) return;
      view.dialogId = null;
      this.#options.emit({ type: "dialog", tabId: view.tabId, dialog: null }, view.owner);
    } else if (event.kind === "tab.closed" || event.kind === "tab.crashed") {
      if (event.tabId !== view.hostTabId) return;
      this.#view = null;
      view.running = false;
      this.#options.emit(
        {
          type: "stopped",
          tabId: view.tabId,
          reason: event.kind === "tab.crashed" ? "The page crashed." : "The tab was closed.",
        },
        view.owner,
      );
    }
  }

  sendInput(input: BrowserViewInput): void {
    const view = this.#view;
    if (!view) return;
    if (input.type === "ack") {
      this.#acknowledge(view, input.sequence);
      return;
    }
    if (!view.running) return;
    const host = this.#options.host;
    const fail = (what: string) => (error: unknown) => this.#options.onError?.(what, error);
    if (input.type === "copy") {
      void host
        .selectionText(view.hostTabId, BROWSER_VIEW_MAX_CLIPBOARD_TEXT)
        .then(({ text }) =>
          this.#options.emit(
            text === null ? { type: "copyTooLarge", tabId: view.tabId } : { type: "copied", tabId: view.tabId, text },
            view.owner,
          ),
        )
        .catch(fail("selectionText"));
      return;
    }
    if (input.type === "dialog") {
      if (view.dialogId !== input.id || view.dialogAnswered) return;
      view.dialogAnswered = true;
      void host.handleDialog(view.hostTabId, input.accept).catch(fail("handleDialog"));
      return;
    }
    const named =
      input.type === "pointer" && input.sequence !== undefined ? view.frames.get(input.sequence) : undefined;
    const pane = paneInputFor(input, named ?? view.lastFrame);
    if (!pane) return;
    if (userAction(input)) this.#options.onUserInput?.(view.tabId);
    this.#queueInput(view, pane);
  }

  /**
   * The host runs every request in its own task, so two `paneInput` calls sent together may run in either order (a key
   * before the click that focuses its field). One call at a time per pane; a mouse move waiting in the queue is replaced
   * by a newer move.
   */
  #queueInput(view: PaneView, input: BrowserPaneInput): void {
    const last = view.inputQueue.at(-1);
    const isMove = (value: BrowserPaneInput | undefined) => value?.type === "pointer" && value.action === "move";
    if (isMove(input) && isMove(last)) view.inputQueue[view.inputQueue.length - 1] = input;
    else view.inputQueue.push(input);
    if (view.inputBusy) return;
    view.inputBusy = true;
    void (async () => {
      try {
        for (let next = view.inputQueue.shift(); next; next = view.inputQueue.shift()) {
          if (this.#options.pickFiles && next.type === "pointer") {
            if (next.action === "down" && next.button === "left") {
              const handled = await this.#fileInputClick(view, next.x, next.y).catch((error: unknown) => {
                this.#options.onError?.("fileInput", error);
                return false;
              });
              if (handled) {
                view.swallowUp = true;
                continue;
              }
            } else if (next.action === "up" && view.swallowUp) {
              view.swallowUp = false;
              continue;
            }
          }
          await this.#options.host
            .paneInput(view.hostTabId, next)
            .catch((error: unknown) => this.#options.onError?.("paneInput", error));
        }
      } finally {
        view.inputBusy = false;
      }
    })();
  }

  /** The page asked for files at this point: ask the person with the app's picker and hand the files to the page. */
  async #fileInputClick(view: PaneView, x: number, y: number): Promise<boolean> {
    const pick = this.#options.pickFiles;
    if (!pick) return false;
    const mark = randomUUID();
    const { value } = await this.#options.host.evaluate(view.hostTabId, uploadTargetProbe(x, y, mark, false));
    if (!isUploadProbe(value)) return false;
    const paths = await pick({ multiple: value.multiple, accept: value.accept }, view.owner);
    if (paths && paths.length > 0) await this.#uploadMarked(view, mark, paths);
    return true;
  }

  /**
   * Files dropped on the pane: no real drag and drop, the files go through the host's `uploadFiles` to the input at that
   * point (or to the element there that opens a chooser).
   */
  async dropFiles(drop: LiveViewDrop): Promise<void> {
    const view = this.#view;
    if (!view?.running) return;
    const named = drop.sequence === undefined ? undefined : view.frames.get(drop.sequence);
    const frame = named ?? view.lastFrame;
    if (!frame) return;
    this.#options.onUserInput?.(view.tabId);
    const mark = randomUUID();
    try {
      const { value } = await this.#options.host.evaluate(
        view.hostTabId,
        uploadTargetProbe(drop.x * frame.width, drop.y * frame.height, mark, true),
      );
      if (isUploadProbe(value)) await this.#uploadMarked(view, mark, drop.paths);
    } catch (error) {
      this.#options.onError?.("dropFiles", error);
    }
  }

  /** The files go to the element the probe marked, then the mark is removed. */
  async #uploadMarked(view: PaneView, mark: string, paths: string[]): Promise<void> {
    const host = this.#options.host;
    try {
      await host.uploadFiles(
        view.hostTabId,
        { kind: "css", selector: `[${UPLOAD_MARK}="${mark}"]` },
        paths.slice(0, MAX_DROPPED_FILES),
      );
    } finally {
      await host
        .evaluate(
          view.hostTabId,
          `document.querySelectorAll('[${UPLOAD_MARK}]').forEach((e) => e.removeAttribute('${UPLOAD_MARK}'))`,
        )
        .catch(() => undefined);
    }
  }

  #frame(view: PaneView, data: string, width: number, height: number): void {
    const image = new Uint8Array(Buffer.from(data, "base64"));
    view.lastFrame = { width, height };
    if (view.inFlight.size >= (this.#options.maxInFlight ?? 3)) {
      view.pending = { image, width, height };
      return;
    }
    this.#send(view, image, width, height);
  }

  #send(view: PaneView, image: Uint8Array, width: number, height: number): void {
    this.#sequence += 1;
    const sequence = this.#sequence;
    view.inFlight.add(sequence);
    view.frames.set(sequence, { width, height });
    if (view.frames.size > MAX_REMEMBERED_FRAMES) {
      const oldest = view.frames.keys().next().value;
      if (oldest !== undefined) view.frames.delete(oldest);
    }
    this.#options.emit({ type: "frame", tabId: view.tabId, sequence, width, height, image }, view.owner);
  }

  #acknowledge(view: PaneView, sequence: number): void {
    for (const sent of [...view.inFlight]) if (sent <= sequence) view.inFlight.delete(sent);
    for (const known of [...view.frames.keys()]) if (known < sequence) view.frames.delete(known);
    const pending = view.pending;
    if (pending && view.inFlight.size < (this.#options.maxInFlight ?? 3)) {
      view.pending = null;
      this.#send(view, pending.image, pending.width, pending.height);
    }
  }

  #enqueue(run: () => Promise<void>): Promise<void> {
    const next = this.#chain.then(run, run);
    this.#chain = next.catch(() => undefined);
    return next;
  }

  #watchFrames(view: PaneView, attempt: number): void {
    clearTimeout(view.watch);
    const wait = this.#options.frameWatchMs ?? 400;
    if (wait <= 0 || attempt >= 3) return;
    const seen = view.rawFrames;
    view.watch = setTimeout(() => {
      if (this.#view !== view || !view.running || view.rawFrames !== seen) return;
      void this.#enqueue(async () => {
        const shown = this.#shown?.tabId === view.tabId ? this.#shown.geometry : null;
        if (this.#view !== view || !view.running || !shown || view.rawFrames !== seen) return;
        const host = this.#options.host;
        try {
          await host.screencastStop(view.hostTabId);
          await host.screencastStart(view.hostTabId, { quality: 70, ...screencastBox(shown) });
          await host.setViewport(view.hostTabId, shown.width, shown.height, shown.scale);
          this.#watchFrames(view, attempt + 1);
        } catch (error) {
          this.#options.onError?.("pane", error);
        }
      });
    }, wait);
  }

  /** Brings the host in line: screencast on when wanted and shown, off otherwise, viewport and box follow the panel. */
  #sync(quiet: boolean): Promise<void> {
    return this.#enqueue(async () => {
      const view = this.#view;
      if (!view) return;
      const shown = this.#shown?.tabId === view.tabId ? this.#shown.geometry : null;
      const host = this.#options.host;
      try {
        if (!shown) {
          clearTimeout(view.watch);
          if (view.running) {
            view.running = false;
            await host.screencastStop(view.hostTabId);
          }
          return;
        }
        if (view.running && sameGeometry(view.started, shown)) return;
        const box = screencastBox(shown);
        const old = view.running && view.started ? screencastBox(view.started) : null;
        if (old && old.maxWidth === box.maxWidth && old.maxHeight === box.maxHeight) {
          // Same frame box: the viewport change itself makes Chrome send a new frame.
          await host.setViewport(view.hostTabId, shown.width, shown.height, shown.scale);
          view.started = shown;
          this.#watchFrames(view, 0);
          return;
        }
        if (view.running) {
          view.running = false;
          await host.screencastStop(view.hostTabId);
        }
        view.inFlight.clear();
        view.pending = null;
        view.running = true;
        view.started = shown;
        await host.screencastStart(view.hostTabId, { quality: 70, ...box });
        // After the start: a static page sends no frame until something changes, and the size change is that change.
        await host.setViewport(view.hostTabId, shown.width, shown.height, shown.scale);
        this.#watchFrames(view, 0);
      } catch (error) {
        view.running = false;
        if (this.#view === view) this.#view = null;
        this.#options.onError?.("pane", error);
        if (!quiet) throw error instanceof Error ? error : new Error(String(error));
        this.#options.emit(
          { type: "stopped", tabId: view.tabId, reason: error instanceof Error ? error.message : String(error) },
          view.owner,
        );
      }
    });
  }
}

/** The geometry a hosted tab gets when the panel size is not known yet. */
/** @public Not called yet: the Rust bridge keeps it for the probe and wiring work. */
export const DEFAULT_PANE_GEOMETRY = DEFAULT_GEOMETRY;

/** The two things `BrowserViewClient` offers to the IPC handlers (start, stop, sendInput), with the hosted pane first. */
export interface RemoteViewPort<E> {
  start(tabId: string, owner: number): Effect.Effect<void, E>;
  stop(owner?: number): Effect.Effect<void, E>;
  sendInput(input: BrowserViewInput): void;
}

/**
 * Routes the live view calls: a tab the host holds (while the local server is the active one) streams from the host,
 * everything else goes to the remote view client unchanged.
 */
export class BrowserViewRouter<E> implements RemoteViewPort<E> {
  readonly #remote: RemoteViewPort<E>;
  readonly #pane: Pick<RustHostedView, "hosts" | "start" | "stop" | "sendInput" | "active" | "dropFiles">;
  readonly #isLocal: () => boolean;
  readonly #wrap: (cause: unknown) => E;

  constructor(
    remote: RemoteViewPort<E>,
    pane: Pick<RustHostedView, "hosts" | "start" | "stop" | "sendInput" | "active" | "dropFiles">,
    isLocal: () => boolean,
    wrap: (cause: unknown) => E,
  ) {
    this.#remote = remote;
    this.#pane = pane;
    this.#isLocal = isLocal;
    this.#wrap = wrap;
  }

  start = (tabId: string, owner: number): Effect.Effect<undefined, E> => {
    if (this.#isLocal() && this.#pane.hosts(tabId)) {
      return Effect.flatMap(this.#remote.stop(owner), () =>
        Effect.tryPromise({ try: () => this.#pane.start(tabId, owner).then(() => undefined), catch: this.#wrap }),
      );
    }
    return Effect.flatMap(Effect.tryPromise({ try: () => this.#pane.stop(owner), catch: this.#wrap }), () =>
      Effect.as(this.#remote.start(tabId, owner), undefined),
    );
  };

  stop = (owner?: number): Effect.Effect<void, E> =>
    Effect.flatMap(Effect.tryPromise({ try: () => this.#pane.stop(owner), catch: this.#wrap }), () =>
      this.#remote.stop(owner),
    );

  sendInput(input: BrowserViewInput): void {
    if (this.#pane.active()) this.#pane.sendInput(input);
    else this.#remote.sendInput(input);
  }

  /** Files dropped on the live view: only a hosted page takes them; other views ignore the drop. */
  dropFiles = (drop: LiveViewDrop): void => {
    if (this.#pane.active()) void this.#pane.dropFiles(drop);
  };
}
