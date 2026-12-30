import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installPageDrags, needsPageDrags } from "./page-drags";

const WEBVIEW2 =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36 Edg/141.0.0.0";
const MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

class FakeTransfer {
  effectAllowed = "all";
  dropEffect = "none";
  readonly #data = new Map<string, string>();
  get types(): string[] {
    return [...this.#data.keys()];
  }
  setData(type: string, value: string): void {
    this.#data.set(type, value);
  }
  getData(type: string): string {
    return this.#data.get(type) ?? "";
  }
}

class FakeDragEvent extends MouseEvent {
  readonly dataTransfer: FakeTransfer | null;
  constructor(type: string, init: MouseEventInit & { dataTransfer?: FakeTransfer } = {}) {
    super(type, init);
    this.dataTransfer = init.dataTransfer ?? null;
  }
}

class FakePointerEvent extends MouseEvent {
  readonly pointerType: string;
  constructor(type: string, init: MouseEventInit & { pointerType?: string } = {}) {
    super(type, init);
    this.pointerType = init.pointerType ?? "mouse";
  }
}

const EVENTS = ["dragenter", "dragover", "dragleave", "drop", "dragend", "pointercancel"];

function row(id: string): HTMLElement {
  const element = document.createElement("div");
  element.id = id;
  element.draggable = true;
  element.setAttribute("draggable", "true");
  document.body.append(element);
  return element;
}

function pointer(type: string, init: MouseEventInit & { pointerType?: string } = {}): void {
  document.body.dispatchEvent(new FakePointerEvent(type, { bubbles: true, cancelable: true, buttons: 1, ...init }));
}

function startDrag(source: Element): boolean {
  return source.dispatchEvent(
    new FakeDragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: new FakeTransfer() }),
  );
}

describe("drags of the page in WebView2", () => {
  let log: string[];
  let under: Element | null;
  let from: HTMLElement;
  let to: HTMLElement;

  const setUp = (userAgent: string) => {
    Object.assign(window, { __TAURI__: {} });
    installPageDrags(window, userAgent);
  };

  beforeEach(() => {
    log = [];
    under = null;
    vi.stubGlobal("DataTransfer", FakeTransfer);
    vi.stubGlobal("DragEvent", FakeDragEvent);
    vi.stubGlobal("PointerEvent", FakePointerEvent);
    Object.assign(document, { elementFromPoint: () => under });
    from = row("from");
    to = row("to");
    from.addEventListener("dragstart", (event) => event.dataTransfer?.setData("text/plain", "agent-1"));
    to.addEventListener("dragover", (event) => event.preventDefault());
    to.addEventListener("drop", (event) => log.push(`data ${event.dataTransfer?.getData("text/plain")}`));
    for (const element of [from, to])
      for (const type of EVENTS) element.addEventListener(type, () => log.push(`${type} ${element.id}`));
  });

  afterEach(() => {
    pointer("pointercancel");
    document.body.replaceChildren();
    Reflect.deleteProperty(document, "elementFromPoint");
    Reflect.deleteProperty(window, "__TAURI__");
    vi.unstubAllGlobals();
  });

  it("runs only in WebView2 on Windows", () => {
    expect(needsPageDrags(WEBVIEW2)).toBe(true);
    expect(needsPageDrags(MAC)).toBe(false);
    setUp(MAC);
    expect(startDrag(from)).toBe(true);
  });

  it("drops the item with its data on the element under the pointer", () => {
    setUp(WEBVIEW2);
    expect(startDrag(from)).toBe(false);
    under = to;
    pointer("pointermove");
    pointer("pointerup", { buttons: 0 });
    expect(log).toEqual([
      "pointercancel from",
      "dragenter to",
      "dragover to",
      "dragover to",
      "data agent-1",
      "drop to",
      "dragend from",
    ]);
  });

  it("does not click the item after its drop", () => {
    setUp(WEBVIEW2);
    const clicked = vi.fn();
    to.addEventListener("click", clicked);
    startDrag(from);
    under = to;
    pointer("pointerup", { buttons: 0 });
    to.click();
    expect(clicked).not.toHaveBeenCalled();
  });

  it("ends without a drop on Escape and where nothing takes the item", () => {
    setUp(WEBVIEW2);
    startDrag(from);
    under = to;
    pointer("pointermove");
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    expect(log.slice(-2)).toEqual(["dragleave to", "dragend from"]);
    log.length = 0;
    startDrag(from);
    under = from;
    pointer("pointerup", { buttons: 0 });
    expect(log).not.toContain("drop from");
    expect(log.at(-1)).toBe("dragend from");
  });

  it("leaves a drag that the page refused, and a drag with a finger, alone", () => {
    setUp(WEBVIEW2);
    from.addEventListener("dragstart", (event) => event.preventDefault(), { once: true });
    startDrag(from);
    under = to;
    pointer("pointermove");
    expect(log).toEqual([]);
    pointer("pointerdown", { pointerType: "touch" });
    expect(startDrag(from)).toBe(true);
  });
});
