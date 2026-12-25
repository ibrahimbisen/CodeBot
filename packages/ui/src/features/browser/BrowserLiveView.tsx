import {
  BROWSER_LIVE_VIEW_MAX_PASTE_TEXT,
  type BrowserDesktopApi,
  type BrowserLiveViewDialog,
  type BrowserLiveViewEvent,
  type BrowserLiveViewInput,
} from "@codebot/contracts/ipc";
import { AlertDialog, Button, ErrorReference, Globe2, Textarea, TOAST_DURATION, toast } from "@codebot/ui";
import { writeClipboardText } from "@codebot/ui/clipboard";
import { useText } from "@codebot/ui/text";
import { errorReference } from "@codebot/user-errors";
import { createEffect, createMemo, createSignal, createStore, onCleanup, Show } from "solid-js";

const ALT = 1;
const CONTROL = 2;
const META = 4;
const SHIFT = 8;

export type BrowserViewRuntime = Pick<
  BrowserDesktopApi,
  "startLiveView" | "stopLiveView" | "sendLiveViewInput" | "dropLiveViewFiles" | "onLiveViewEvent"
>;

interface LiveViewFrame {
  sequence: number;
  width: number;
  height: number;
  image: Uint8Array;
}

interface BrowserLiveViewProps {
  runtime: BrowserViewRuntime;
  tabId: string;
  active: boolean;
  clipboard: boolean;
  site?: string | undefined;
  /** The connection to the computer of the page; `null` while there is none. */
  session?: number | null | undefined;
  onFrameSize?: (size: { width: number; height: number }) => void;
  onHistoryButton?: ((direction: "back" | "forward", release: boolean) => boolean) | undefined;
}

export function browserPageSite(url: string | undefined): string | undefined {
  if (!url) return undefined;
  try {
    return new URL(url).hostname || undefined;
  } catch {
    return undefined;
  }
}

export default function BrowserLiveView(props: BrowserLiveViewProps) {
  const runtime = props.runtime;
  const { t, errorMessage, sourceText } = useText();
  const [state, setState] = createStore<{ live: boolean; message: string | null; reference: string | null }>({
    live: false,
    message: null,
    reference: null,
  });
  const [canvas, setCanvas] = createSignal<HTMLCanvasElement>();
  const [editor, setEditor] = createSignal<HTMLTextAreaElement>();
  const [frame, setFrame] = createSignal<{ sequence: number; width: number; height: number }>();
  const [dialog, setDialog] = createSignal<BrowserLiveViewDialog | null>(null);
  let root: HTMLDivElement | undefined;
  // The page opens and closes its dialogs by itself (often an agent drives it), maybe while the person types in the
  // message box. The dialog takes the focus only from this live view, or when no element has the focus.
  const focusIsHere = () => {
    const active = root?.ownerDocument.activeElement;
    return !active || active === active.ownerDocument.body || root?.contains(active) === true;
  };
  let pendingFrame: Promise<void> | undefined;
  let queuedFrame: LiveViewFrame | undefined;
  let stream = 0;

  // A view that failed or ended starts again by itself, each time after a longer pause, while the person looks at it.
  const [attempt, setAttempt] = createSignal(0);
  const session = createMemo<number | undefined>((previous) => props.session ?? previous);
  const shownTabId = createMemo(() => props.tabId);
  const active = createMemo(() => props.active);
  let interruptedTabId: string | undefined;
  let interruptions = 0;
  let pictured = false;
  let shownSession: number | undefined;
  let restartTimer: number | undefined;
  let pictureTimer: number | undefined;
  const stopTimers = () => {
    window.clearTimeout(restartTimer);
    window.clearTimeout(pictureTimer);
  };
  onCleanup(stopTimers);
  const interrupted = (tabId: string, message: string, reference: string | null) => {
    stopTimers();
    abandonStream();
    setState(() => ({ live: false, message, reference }));
    interruptedTabId = tabId;
    const pause =
      props.session === null
        ? OFFLINE_PAUSE_MS
        : RESTART_PAUSES_MS[Math.min(interruptions, RESTART_PAUSES_MS.length - 1)];
    interruptions += 1;
    restartTimer = window.setTimeout(() => setAttempt((count) => count + 1), pause);
  };
  const waitForPicture = (tabId: string) => {
    const limit = PICTURE_WAIT_MS * Math.min(interruptions + 1, 4);
    pictureTimer = window.setTimeout(() => {
      if (!dialog()) interrupted(tabId, t("browser.liveView.noPicture"), null);
    }, limit);
  };
  const tryAgain = () => {
    interruptedTabId = undefined;
    setAttempt((count) => count + 1);
  };

  const abandonStream = () => {
    stream += 1;
    pendingFrame = undefined;
    queuedFrame = undefined;
    setFrame(undefined);
    setDialog(null);
  };

  const draw = async (next: LiveViewFrame) => {
    const element = canvas();
    const context = element?.getContext("2d");
    if (!element || !context) return;
    const drawnFor = stream;
    const bitmap = await createImageBitmap(new Blob([new Uint8Array(next.image)], { type: "image/jpeg" }));
    if (drawnFor !== stream) {
      bitmap.close();
      return;
    }
    if (element.width !== bitmap.width || element.height !== bitmap.height) {
      element.width = bitmap.width;
      element.height = bitmap.height;
    }
    context.drawImage(bitmap, 0, 0);
    bitmap.close();
    setFrame({ sequence: next.sequence, width: next.width, height: next.height });
  };

  const decode = (next: LiveViewFrame) => {
    const drawing: Promise<void> = draw(next)
      .catch(() => undefined)
      .finally(() => {
        if (pendingFrame !== drawing) return;
        pendingFrame = undefined;
        const queued = queuedFrame;
        queuedFrame = undefined;
        if (queued) decode(queued);
      });
    pendingFrame = drawing;
  };

  let pendingCopy: ((answer: CopyAnswer) => void) | undefined;
  const settleCopy = (answer: CopyAnswer) => {
    const settle = pendingCopy;
    pendingCopy = undefined;
    settle?.(answer);
  };
  onCleanup(() => settleCopy(null));

  let sendingFiles = false;
  const tellFiles = (event: Extract<BrowserLiveViewEvent, { type: "files" }>) => {
    sendingFiles = event.state === "sending";
    if (event.state === "failed") {
      const { message, reference } = event;
      toast.error(t("browser.liveView.dropFailed"), {
        id: FILES_TOAST,
        duration: TOAST_DURATION,
        error: Object.assign(new Error(message), { reference }),
        fallback: t("error.backend.browserDropFailed"),
      });
    } else if (event.state === "sent") toast.dismiss(FILES_TOAST);
    else toast.loading(t("browser.liveView.sendingFiles"), { id: FILES_TOAST, duration: Number.POSITIVE_INFINITY });
  };
  onCleanup(() => {
    if (sendingFiles) toast.dismiss(FILES_TOAST);
  });

  const stopListening = runtime.onLiveViewEvent((event) => {
    if (event.type === "files") {
      tellFiles(event);
      return;
    }
    if (event.tabId !== props.tabId) return;
    if (event.type === "copied") {
      settleCopy({ text: event.text });
      return;
    }
    if (event.type === "copyTooLarge") {
      settleCopy("tooLarge");
      return;
    }
    if (event.type === "dialog") {
      setDialog(event.dialog);
      return;
    }
    if (event.type === "contextMenu") {
      const { items, link, image } = event;
      root?.dispatchEvent(new CustomEvent("codebot-page-menu", { bubbles: true, detail: { items, link, image } }));
      return;
    }
    if (event.type === "stopped") {
      settleCopy(null);
      interrupted(event.tabId, sourceText(event.reason), null);
      return;
    }
    stopTimers();
    pictured = true;
    interruptedTabId = undefined;
    interruptions = 0;
    if (!state.live) setState(() => ({ live: true, message: "", reference: null }));
    if (pendingFrame) {
      queuedFrame = event;
      return;
    }
    decode(event);
  });
  onCleanup(stopListening);

  const [pageVisible, setPageVisible] = createSignal(!document.hidden);
  const updatePageVisible = () => setPageVisible(!document.hidden);
  document.addEventListener("visibilitychange", updatePageVisible);
  onCleanup(() => document.removeEventListener("visibilitychange", updatePageVisible));
  let pausedTabId: string | undefined;

  createEffect(
    () => ({
      tabId: shownTabId(),
      open: active(),
      visible: pageVisible(),
      connection: session(),
      attempt: attempt(),
    }),
    ({ tabId, open, visible, connection }) => {
      if (!open) {
        pausedTabId = undefined;
        interruptedTabId = undefined;
      }
      if (!open || !visible) return;
      abandonStream();
      pictured = false;
      if (connection !== shownSession) interruptedTabId = undefined;
      shownSession = connection;
      if (interruptedTabId !== tabId) {
        interruptions = 0;
        if (pausedTabId !== tabId || !state.live) setState(() => ({ live: false, message: null, reference: null }));
      }
      pausedTabId = undefined;
      let current = true;
      void runtime.startLiveView(tabId).then(
        () => {
          if (current && !pictured) waitForPicture(tabId);
        },
        (error: unknown) => {
          if (current) interrupted(tabId, errorMessage(error, t("browser.liveView.failed")), errorReference(error));
        },
      );
      return () => {
        current = false;
        stopTimers();
        pausedTabId = document.hidden ? tabId : undefined;
        void runtime.stopLiveView().catch(() => undefined);
      };
    },
  );

  createEffect(
    () => ({ drawn: frame(), onFrameSize: props.onFrameSize }),
    ({ drawn, onFrameSize }) => {
      if (drawn) onFrameSize?.({ width: drawn.width, height: drawn.height });
    },
  );

  const send = (input: BrowserLiveViewInput) => {
    void runtime.sendLiveViewInput(input).catch(() => undefined);
  };

  const answerDialog = (accept: boolean) => {
    const open = dialog();
    if (!open) return;
    setDialog(null);
    send({ type: "dialog", id: open.id, accept });
  };

  createEffect(
    () => frame(),
    (drawn) => {
      if (!drawn) return;
      send({ type: "ack", sequence: drawn.sequence });
    },
  );

  const point = (event: MouseEvent): { x: number; y: number; sequence: number } | null => {
    const bounds = canvas()?.getBoundingClientRect();
    const size = frame();
    if (!bounds || !size || bounds.width === 0 || bounds.height === 0) return null;
    if (size.width === 0 || size.height === 0) return null;
    const scale = Math.min(bounds.width / size.width, bounds.height / size.height);
    const width = size.width * scale;
    const height = size.height * scale;
    const x = (event.clientX - bounds.left - (bounds.width - width) / 2) / width;
    const y = (event.clientY - bounds.top - (bounds.height - height) / 2) / height;
    if (x < 0 || x > 1 || y < 0 || y > 1) return null;
    return { x, y, sequence: size.sequence };
  };

  const historyButton = (event: MouseEvent, release: boolean): boolean => {
    if (event.button !== 3 && event.button !== 4) return false;
    const direction = event.button === 3 ? "back" : "forward";
    if (!props.onHistoryButton?.(direction, release)) return true;
    event.preventDefault();
    return true;
  };
  const pointer = (event: MouseEvent, action: "move" | "down" | "up") => {
    if (action !== "move" && historyButton(event, action === "up")) return;
    const at = point(event);
    if (!at) return;
    send({
      type: "pointer",
      action,
      ...at,
      button: event.button === 1 ? "middle" : event.button === 2 ? "right" : "left",
      clickCount: Math.min(Math.max(event.detail, 1), 3),
      modifiers: modifiers(event),
    });
  };

  const copy = (cut: boolean) => {
    if (pendingCopy) return;
    let failure: "empty" | "tooLarge" | "late" | undefined;
    let copied = "";
    const answer = new Promise<CopyAnswer>((resolve) => {
      pendingCopy = resolve;
    });
    const wait = window.setTimeout(() => settleCopy("late"), COPY_WAIT_MS);
    const text = answer.then((reply) => {
      window.clearTimeout(wait);
      if (reply === "tooLarge" || reply === "late" || !reply?.text) {
        failure = reply === "tooLarge" || reply === "late" ? reply : "empty";
        throw new Error("The host sent no text to copy.");
      }
      copied = reply.text;
      return new Blob([reply.text], { type: "text/plain" });
    });
    send({ type: "copy" });
    const written = writeClipboard(text).catch((error: unknown) => {
      if (!copied) throw error;
      return writeClipboardText(copied);
    });
    void written.then(
      () => {
        if (cut) send({ type: "cut", text: copied });
      },
      (error) => {
        if (failure === "tooLarge") toast.error(t("browser.liveView.copyTooLarge"));
        else if (failure !== "empty") toast.error(t("browser.liveView.copyFailed"), { error });
      },
    );
  };

  // Input methods (Chinese, Japanese, Korean) need an editable element: a hidden textarea takes the focus when the page is
  // clicked, and its composition events go to the page as composition input (the text still being composed, then the
  // finished text). The canvas keeps drawing, the textarea draws nothing.
  const composition = (text: string, commit: boolean) =>
    send({
      type: "ime",
      text,
      selectionStart: text.length,
      selectionEnd: text.length,
      ...(commit ? { commit: true } : {}),
    });
  const composing = (event: KeyboardEvent) => event.isComposing || event.keyCode === 229 || event.key === "Process";
  const focusInput = () => (editor() ?? canvas())?.focus({ preventScroll: true });
  const placeEditor = (event: MouseEvent) => {
    const element = editor();
    const bounds = element?.parentElement?.getBoundingClientRect();
    if (!element || !bounds) return;
    element.style.left = `${Math.max(0, event.clientX - bounds.left)}px`;
    element.style.top = `${Math.max(0, event.clientY - bounds.top)}px`;
  };

  const key = (event: KeyboardEvent, action: "down" | "up") => {
    if (composing(event)) return;
    if (closesTab(event)) return;
    const letter = clipboardLetter(event);
    if (letter !== "v" || !props.clipboard) event.preventDefault();
    send({ type: "key", action, key: event.key, code: event.code, modifiers: modifiers(event) });
    if (action === "down" && letter) {
      if (!props.clipboard)
        toast.error(t("browser.liveView.clipboardUnsupported"), { id: CLIPBOARD_UNSUPPORTED_TOAST });
      else if (letter !== "v") copy(letter === "x");
    }
    if (action === "down" && event.key.length === 1 && !event.ctrlKey && !event.metaKey) {
      send({ type: "key", action: "char", key: event.key, code: event.code, text: event.key });
    }
  };

  const paste = (event: ClipboardEvent) => {
    event.preventDefault();
    if (!props.clipboard) {
      toast.error(t("browser.liveView.clipboardUnsupported"), { id: CLIPBOARD_UNSUPPORTED_TOAST });
      return;
    }
    const text = event.clipboardData?.getData("text/plain") ?? "";
    if (!text) {
      toast.error(t("browser.liveView.pasteTextOnly"));
      return;
    }
    if (text.length > BROWSER_LIVE_VIEW_MAX_PASTE_TEXT) {
      toast.error(t("browser.liveView.pasteTooLong"));
      return;
    }
    send({ type: "paste", text });
  };

  const menuCopy = (cut: boolean) => {
    if (props.clipboard) copy(cut);
    else toast.error(t("browser.liveView.clipboardUnsupported"), { id: CLIPBOARD_UNSUPPORTED_TOAST });
  };

  createEffect(
    () => canvas(),
    (element) => {
      if (!element) return;
      const document = element.ownerDocument;
      const isOnView = (event: Event) => {
        const input = editor();
        return (
          event.target === element ||
          document.activeElement === element ||
          (input !== undefined && (event.target === input || document.activeElement === input))
        );
      };
      // WebKit runs its copy and cut commands without a selection only when the page takes these events.
      const allowCopy = (event: Event) => {
        if (isOnView(event)) event.preventDefault();
      };
      const clipboardEvent = (event: ClipboardEvent) => {
        if (!isOnView(event)) return;
        event.stopImmediatePropagation();
        if (event.type === "paste") paste(event);
        else menuCopy(event.type === "cut");
      };
      for (const type of CLIPBOARD_EVENTS) document.addEventListener(type, clipboardEvent, true);
      for (const type of ALLOW_EVENTS) document.addEventListener(type, allowCopy, true);
      return () => {
        for (const type of ALLOW_EVENTS) document.removeEventListener(type, allowCopy, true);
        for (const type of CLIPBOARD_EVENTS) document.removeEventListener(type, clipboardEvent, true);
      };
    },
  );

  return (
    <div
      ref={(element) => {
        root = element;
        element.addEventListener("codebot-page-select-all", () =>
          send({ type: "key", action: "down", key: "a", code: "KeyA", modifiers: CONTROL }),
        );
      }}
      class="browser-live-view"
    >
      <canvas
        ref={setCanvas}
        tabindex="0"
        role="img"
        aria-label={t("browser.liveView.label")}
        hidden={!state.live}
        onMouseMove={(event) => pointer(event, "move")}
        onMouseDown={(event) => {
          placeEditor(event);
          event.preventDefault();
          focusInput();
          pointer(event, "down");
        }}
        onMouseUp={(event) => pointer(event, "up")}
        onContextMenu={(event) => event.preventDefault()}
        onDragOver={(event) => {
          if (event.dataTransfer?.types.includes("Files")) event.preventDefault();
        }}
        onDrop={(event) => {
          // The host takes the paths and gives the files to the page as a real drag.
          event.preventDefault();
          const files = [...(event.dataTransfer?.files ?? [])];
          const at = point(event);
          if (files.length === 0 || !at) return;
          void runtime.dropLiveViewFiles(files, at).catch((error: unknown) =>
            toast.error(t("browser.liveView.dropFailed"), {
              error,
              fallback: t("error.backend.browserDropFailed"),
            }),
          );
        }}
        onWheel={(event) => {
          const at = point(event);
          if (!at) return;
          if (event.ctrlKey) event.preventDefault();
          send({
            type: "pointer",
            action: "wheel",
            ...at,
            button: "left",
            deltaX: event.deltaX,
            deltaY: event.deltaY,
            modifiers: modifiers(event),
          });
        }}
        onKeyDown={(event) => key(event, "down")}
        onKeyUp={(event) => key(event, "up")}
      />
      <Textarea
        ref={setEditor}
        class="browser-live-view-ime"
        // Keys go to the page, not into a text field here: no typing sound.
        data-cuelume-type={undefined}
        tabindex="-1"
        aria-label={t("browser.liveView.label")}
        autocomplete="off"
        autocapitalize="off"
        spellcheck={false}
        rows={1}
        onKeyDown={(event) => key(event, "down")}
        onKeyUp={(event) => key(event, "up")}
        onCompositionUpdate={(event) => composition(event.data, false)}
        onCompositionEnd={(event) => {
          composition(event.data, event.data !== "");
          event.currentTarget.value = "";
        }}
        onInput={(event) => {
          event.currentTarget.value = "";
        }}
      />
      <Show when={!state.live}>
        <div class="browser-empty-state">
          <span>
            {state.message ?? (dialog() ? t("browser.liveView.dialog.waiting") : t("browser.liveView.connecting"))}
          </span>
          <ErrorReference reference={state.reference} />
          <Show when={state.message}>
            <Button variant="secondary" size="sm" onClick={tryAgain}>
              {t("common.tryAgain")}
            </Button>
          </Show>
        </div>
      </Show>
      <AlertDialog.Root
        open={dialog() !== null}
        modal={false}
        onOpenChange={(open) => {
          if (!open) answerDialog(false);
        }}
      >
        <Show when={dialog()}>
          {(open) => (
            <div class="browser-live-view-dialog-scrim">
              <AlertDialog.Content
                class="browser-live-view-dialog"
                onOpenAutoFocus={(event) => event.preventDefault()}
                onCloseAutoFocus={(event) => {
                  event.preventDefault();
                  if (focusIsHere()) focusInput();
                }}
                onInteractOutside={(event) => event.preventDefault()}
                onEscapeKeyDown={(event) => {
                  const view = canvas()?.parentElement;
                  if (!(event.target instanceof Node && view?.contains(event.target))) event.preventDefault();
                }}
              >
                <AlertDialog.Title class="browser-live-view-dialog-site">
                  <Globe2 aria-hidden="true" />
                  {props.site
                    ? t("browser.liveView.dialog.site", { site: props.site })
                    : t("browser.liveView.dialog.page")}
                </AlertDialog.Title>
                <AlertDialog.Description class="browser-live-view-dialog-message">
                  {open().message || (open().type === "confirm" ? t("browser.liveView.dialog.leave") : "")}
                </AlertDialog.Description>
                <div class="browser-live-view-dialog-actions">
                  <Show when={open().type === "confirm"}>
                    <Button variant="ghost" size="sm" onClick={() => answerDialog(false)}>
                      {t("common.cancel")}
                    </Button>
                  </Show>
                  <Button
                    size="sm"
                    ref={(element: HTMLButtonElement) => {
                      requestAnimationFrame(() => {
                        if (element.isConnected && focusIsHere()) element.focus({ preventScroll: true });
                      });
                    }}
                    onClick={() => answerDialog(true)}
                  >
                    {t("browser.liveView.dialog.ok")}
                  </Button>
                </div>
              </AlertDialog.Content>
            </div>
          )}
        </Show>
      </AlertDialog.Root>
    </div>
  );
}

const CLIPBOARD_EVENTS = ["paste", "copy", "cut"] as const;
const ALLOW_EVENTS = ["beforecopy", "beforecut"] as const;
const CLIPBOARD_UNSUPPORTED_TOAST = "browser-live-view-clipboard-unsupported";
const FILES_TOAST = "browser-live-view-files";

const COPY_WAIT_MS = 10_000;
const RESTART_PAUSES_MS = [1_000, 2_000, 4_000, 8_000, 15_000];
const OFFLINE_PAUSE_MS = 60_000;
const PICTURE_WAIT_MS = 15_000;

type CopyAnswer = { text: string } | "tooLarge" | "late" | null;

function closesTab(event: KeyboardEvent): boolean {
  const command = event.metaKey || event.ctrlKey;
  return command && !event.altKey && (event.code === "KeyW" || event.key.toLowerCase() === "w");
}

function clipboardLetter(event: KeyboardEvent): "c" | "v" | "x" | undefined {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) return undefined;
  const letter = /^[a-z]$/iu.test(event.key)
    ? event.key.toLowerCase()
    : /^Key[A-Z]$/u.test(event.code)
      ? event.code.slice(3).toLowerCase()
      : "";
  return letter === "c" || letter === "v" || letter === "x" ? letter : undefined;
}

function writeClipboard(text: Promise<Blob>): Promise<void> {
  if (typeof ClipboardItem !== "undefined")
    return navigator.clipboard.write([new ClipboardItem({ "text/plain": text })]);
  return text.then((blob) => blob.text()).then((value) => navigator.clipboard.writeText(value));
}

function modifiers(event: MouseEvent | KeyboardEvent): number {
  return (
    (event.altKey ? ALT : 0) + (event.ctrlKey ? CONTROL : 0) + (event.metaKey ? META : 0) + (event.shiftKey ? SHIFT : 0)
  );
}
