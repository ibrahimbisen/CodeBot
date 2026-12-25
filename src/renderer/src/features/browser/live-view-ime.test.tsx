// Input methods in the live view: a hidden textarea takes the focus, and its composition events go to the page as
// composition input (the text still being composed, then the finished text).
import type { BrowserLiveViewEvent, BrowserLiveViewInput } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { toast } from "@codebot/ui";
import BrowserLiveView, { type BrowserViewRuntime } from "@codebot/ui/features/browser/BrowserLiveView";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

function mount() {
  const sent: BrowserLiveViewInput[] = [];
  const runtime: BrowserViewRuntime = {
    startLiveView: vi.fn(async () => undefined),
    stopLiveView: vi.fn(async () => undefined),
    dropLiveViewFiles: async () => undefined,
    sendLiveViewInput: async (input) => {
      sent.push(input);
    },
    onLiveViewEvent: (_listener: (event: BrowserLiveViewEvent) => void) => () => undefined,
  };
  const view = render(() => <BrowserLiveView runtime={runtime} tabId="tab-1" active clipboard />);
  const editor = view.container.querySelector("textarea.browser-live-view-ime");
  const canvas = view.container.querySelector("canvas");
  if (!(editor instanceof HTMLTextAreaElement) || !canvas) throw new Error("The live view did not render.");
  return { sent, editor, canvas };
}

const composition = (type: "compositionupdate" | "compositionend", data: string) =>
  new CompositionEvent(type, { data, bubbles: true });

describe("live view input methods", () => {
  it("sends the composing text and then the finished text", () => {
    const { sent, editor } = mount();
    fireEvent(editor, composition("compositionupdate", "ni"));
    fireEvent(editor, composition("compositionupdate", "你"));
    editor.value = "你好";
    fireEvent(editor, composition("compositionend", "你好"));
    expect(sent).toEqual([
      { type: "ime", text: "ni", selectionStart: 2, selectionEnd: 2 },
      { type: "ime", text: "你", selectionStart: 1, selectionEnd: 1 },
      { type: "ime", text: "你好", selectionStart: 2, selectionEnd: 2, commit: true },
    ]);
    expect(editor.value).toBe("");
  });

  it("ends a cancelled composition without committing text", () => {
    const { sent, editor } = mount();
    fireEvent(editor, composition("compositionupdate", "ri"));
    fireEvent(editor, composition("compositionend", ""));
    expect(sent.at(-1)).toEqual({ type: "ime", text: "", selectionStart: 0, selectionEnd: 0 });
  });

  it("does not send the keys the input method consumes, and still sends plain keys", () => {
    const { sent, editor } = mount();
    fireEvent.keyDown(editor, { key: "Process", code: "KeyN", keyCode: 229 });
    fireEvent.keyDown(editor, { key: "Enter", code: "Enter", isComposing: true });
    fireEvent.keyUp(editor, { key: "Process", code: "KeyN", keyCode: 229 });
    expect(sent).toEqual([]);
    fireEvent.keyDown(editor, { key: "a", code: "KeyA" });
    expect(sent.map((input) => (input.type === "key" ? `${input.action}:${input.key}` : input.type))).toEqual([
      "down:a",
      "char:a",
    ]);
  });

  it("moves the focus to the textarea when the page is clicked", () => {
    const { editor, canvas } = mount();
    fireEvent.mouseDown(canvas, { clientX: 40, clientY: 30 });
    expect(editor).toHaveFocus();
  });

  it("lets the web view copy and cut while the view has the focus, without a selection", () => {
    const { sent, editor } = mount();
    editor.focus();
    for (const type of ["beforecopy", "beforecut"]) {
      expect(fireEvent(editor, new Event(type, { bubbles: true, cancelable: true }))).toBe(false);
      expect(fireEvent(document.body, new Event(type, { bubbles: true, cancelable: true }))).toBe(false);
    }
    editor.blur();
    expect(fireEvent(document.body, new Event("beforecopy", { bubbles: true, cancelable: true }))).toBe(true);
    fireEvent(editor, new Event("copy", { bubbles: true, cancelable: true }));
    expect(sent).toContainEqual({ type: "copy" });
  });

  it("plays no typing sound: the keys go to the page", () => {
    const { editor } = mount();
    expect(editor.hasAttribute("data-cuelume-type")).toBe(false);
  });
});

// A page dialog comes and goes by itself (an agent drives the page): it must not take the keys of the message box.
describe("live view page dialogs and the focus", () => {
  function mountWithEvents() {
    let emit: (event: BrowserLiveViewEvent) => void = () => undefined;
    const runtime: BrowserViewRuntime = {
      startLiveView: vi.fn(async () => undefined),
      stopLiveView: vi.fn(async () => undefined),
      dropLiveViewFiles: async () => undefined,
      sendLiveViewInput: async () => undefined,
      onLiveViewEvent: (listener: (event: BrowserLiveViewEvent) => void) => {
        emit = listener;
        return () => undefined;
      },
    };
    const view = render(() => <BrowserLiveView runtime={runtime} tabId="tab-1" active clipboard />);
    const editor = view.container.querySelector("textarea.browser-live-view-ime");
    if (!(editor instanceof HTMLTextAreaElement)) throw new Error("The live view did not render.");
    const dialog = (open: boolean) =>
      emit({
        type: "dialog",
        tabId: "tab-1",
        dialog: open ? { id: "d1", type: "alert", message: "Saved" } : null,
      });
    return { editor, dialog };
  }
  const nextFrame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

  it("leaves the focus in the message box when the page opens and closes a dialog", async () => {
    const { dialog } = mountWithEvents();
    const messageBox = document.createElement("textarea");
    document.body.append(messageBox);
    messageBox.focus();

    dialog(true);
    const ok = await screen.findByRole("button", { name: "OK" });
    // The dialog's own focus move runs on the next frame.
    await nextFrame();
    expect(ok).not.toHaveFocus();
    expect(messageBox).toHaveFocus();

    dialog(false);
    await waitFor(() => expect(ok).not.toBeInTheDocument());
    expect(messageBox).toHaveFocus();
    messageBox.remove();
  });

  it("still focuses the dialog when the person is in the live view", async () => {
    const { editor, dialog } = mountWithEvents();
    editor.focus();
    dialog(true);
    const ok = await screen.findByRole("button", { name: "OK" });
    await waitFor(() => expect(ok).toHaveFocus());
  });
});

describe("live view and dropped files", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    toast.dismiss();
  });

  it("says why the page did not get the files", async () => {
    vi.stubGlobal("createImageBitmap", async () => ({ width: 8, height: 5, close: () => undefined }));
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(Object.assign({ drawImage: vi.fn() }));
    let emit: (event: BrowserLiveViewEvent) => void = () => undefined;
    const acked = vi.fn();
    const drop = vi.fn(async () => {
      throw new Error(sourceText("error.backend.browserDropOtherComputer"));
    });
    const runtime: BrowserViewRuntime = {
      startLiveView: async () => undefined,
      stopLiveView: async () => undefined,
      dropLiveViewFiles: drop,
      sendLiveViewInput: async (input) => {
        if (input.type === "ack") acked();
      },
      onLiveViewEvent: (listener) => {
        emit = listener;
        return () => undefined;
      },
    };
    const view = render(() => <BrowserLiveView runtime={runtime} tabId="tab-1" active clipboard />);
    emit({ type: "frame", tabId: "tab-1", sequence: 3, width: 80, height: 50, image: new Uint8Array([1]) });
    await waitFor(() => expect(acked).toHaveBeenCalled());
    const canvas = view.container.querySelector("canvas");
    if (!canvas) throw new Error("The live view did not render.");
    vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 80, 50));
    const file = new File(["text"], "notes.txt");
    fireEvent.drop(canvas, { clientX: 40, clientY: 25, dataTransfer: { files: [file], types: ["Files"] } });
    expect(drop).toHaveBeenCalledWith([file], expect.objectContaining({ sequence: 3 }));
    await waitFor(() =>
      expect(toast.getToasts().at(-1)).toMatchObject({
        title: "The page did not get the files",
        description: sourceText("error.backend.browserDropOtherComputer"),
      }),
    );
  });

  it("shows files on their way to another computer, and what becomes of them", () => {
    let emit: (event: BrowserLiveViewEvent) => void = () => undefined;
    const runtime: BrowserViewRuntime = {
      startLiveView: async () => undefined,
      stopLiveView: async () => undefined,
      dropLiveViewFiles: async () => undefined,
      sendLiveViewInput: async () => undefined,
      onLiveViewEvent: (listener) => {
        emit = listener;
        return () => undefined;
      },
    };
    const view = render(() => <BrowserLiveView runtime={runtime} tabId="tab-1" active clipboard />);
    const shown = () => toast.getToasts().map((item) => ("title" in item ? [item.type, item.title] : null));
    const sending = ["loading", "Sending the files to the page…"];
    emit({ type: "files", tabId: "tab-1", state: "sending" });
    expect(shown()).toEqual([sending]);
    emit({ type: "files", tabId: "tab-1", state: "sent" });
    expect(shown()).toEqual([]);

    const ended = sourceText("error.backend.browserViewEnded");
    emit({ type: "files", tabId: "tab-1", state: "sending" });
    emit({ type: "files", tabId: "tab-0", state: "failed", message: ended });
    expect(shown()).toEqual([["error", "The page did not get the files"]]);
    expect(toast.getToasts()[0]).toMatchObject({ description: ended });

    emit({ type: "files", tabId: "tab-1", state: "sending" });
    expect(shown()).toEqual([sending]);
    view.unmount();
    expect(shown()).toEqual([]);
  });
});

// A live view that failed, ended or got no picture must come back without the person.
describe("live view after an interruption", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  async function mountView(start: () => Promise<void> = async () => undefined) {
    let emit: (event: BrowserLiveViewEvent) => void = () => undefined;
    const startLiveView = vi.fn(start);
    const runtime: BrowserViewRuntime = {
      startLiveView,
      stopLiveView: vi.fn(async () => undefined),
      dropLiveViewFiles: async () => undefined,
      sendLiveViewInput: async () => undefined,
      onLiveViewEvent: (listener: (event: BrowserLiveViewEvent) => void) => {
        emit = listener;
        return () => undefined;
      },
    };
    const [shown, setShown] = createSignal<{ tabId: string; active: boolean; session: number | null }>({
      tabId: "tab-1",
      active: true,
      session: 1,
    });
    render(() => (
      <BrowserLiveView
        runtime={runtime}
        tabId={shown().tabId}
        active={shown().active}
        session={shown().session}
        clipboard
      />
    ));
    const pass = (time: number) => vi.advanceTimersByTimeAsync(time);
    await pass(0);
    const show = async (change: Partial<ReturnType<typeof shown>>) => {
      setShown({ ...shown(), ...change });
      await pass(0);
    };
    const frame = (tabId: string) =>
      emit({ type: "frame", tabId, sequence: 1, width: 8, height: 5, image: new Uint8Array([1]) });
    return { startLiveView, emit: (event: BrowserLiveViewEvent) => emit(event), frame, pass, show };
  }
  const ended = "The live view of this page ended.";

  it("starts again after a failure, each time later, and at once with the button", async () => {
    const { startLiveView, pass } = await mountView(() => Promise.reject(new Error(ended)));
    expect(screen.getByText(ended)).toBeInTheDocument();
    await pass(1_000);
    expect(startLiveView).toHaveBeenCalledTimes(2);
    await pass(1_000);
    expect(startLiveView).toHaveBeenCalledTimes(2);
    await pass(1_000);
    expect(startLiveView).toHaveBeenCalledTimes(3);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await pass(0);
    expect(startLiveView).toHaveBeenCalledTimes(4);
  });

  it("says why a view stopped until the next picture comes", async () => {
    const { startLiveView, emit, frame, pass } = await mountView();
    frame("tab-1");
    await pass(60_000);
    expect(startLiveView).toHaveBeenCalledTimes(1);
    emit({ type: "stopped", tabId: "tab-1", reason: ended });
    await pass(1_000);
    expect(startLiveView).toHaveBeenCalledTimes(2);
    expect(screen.getByText(ended)).toBeInTheDocument();
    frame("tab-1");
    await pass(0);
    expect(screen.queryByText(ended)).not.toBeInTheDocument();
  });

  it("starts again when no picture comes", async () => {
    const { startLiveView, pass } = await mountView();
    expect(screen.getByText("Connecting to the page…")).toBeInTheDocument();
    await pass(15_000);
    expect(screen.getByText("No picture of this page came yet. CodeBot tries again.")).toBeInTheDocument();
    await pass(1_000);
    expect(startLiveView).toHaveBeenCalledTimes(2);
  });

  it("waits for the connection to the other computer and starts at once with it", async () => {
    const { startLiveView, emit, pass, show } = await mountView();
    await show({ session: null });
    expect(startLiveView).toHaveBeenCalledTimes(1);
    emit({ type: "stopped", tabId: "tab-1", reason: ended });
    await pass(30_000);
    expect(startLiveView).toHaveBeenCalledTimes(1);
    await show({ session: 2 });
    expect(startLiveView).toHaveBeenCalledTimes(2);
    expect(screen.queryByText(ended)).not.toBeInTheDocument();
  });

  it("does not start while the view is closed, and another tab does not show the old message", async () => {
    const { startLiveView, emit, pass, show } = await mountView();
    emit({ type: "stopped", tabId: "tab-1", reason: ended });
    await show({ tabId: "tab-2" });
    expect(screen.queryByText(ended)).not.toBeInTheDocument();
    const started = startLiveView.mock.calls.length;
    await show({ active: false });
    await pass(120_000);
    expect(startLiveView).toHaveBeenCalledTimes(started);
  });
});
