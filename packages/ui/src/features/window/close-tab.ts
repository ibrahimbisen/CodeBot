const CLOSE_TAB_EVENT = "codebot:close-tab";
const POINTER_FOCUS_MS = 300;
const LIVE_PAGE = "live-page";

let zone: Element | null = null;
let pointedAt = Number.NEGATIVE_INFINITY;

export function closeTabZone(source?: string): Element {
  const page = source === LIVE_PAGE ? document.getElementById("live-page-panel") : null;
  if (page) return page;
  const active = document.activeElement;
  if (active instanceof HTMLIFrameElement) return active;
  if (zone?.isConnected) return zone;
  return active ?? document.body;
}

export function requestCloseTab(source?: string): boolean {
  const event = new CustomEvent(CLOSE_TAB_EVENT, { bubbles: true, cancelable: true });
  return !closeTabZone(source).dispatchEvent(event);
}

export function onCloseTab(phase: "zone" | "fallback", close: (target: Element) => boolean): () => void {
  const capture = phase === "zone";
  const listener = (event: Event) => {
    if (event.defaultPrevented || !(event.target instanceof Element)) return;
    if (close(event.target)) event.preventDefault();
  };
  window.addEventListener(CLOSE_TAB_EVENT, listener, capture);
  return () => window.removeEventListener(CLOSE_TAB_EVENT, listener, capture);
}

if (typeof window !== "undefined") {
  window.addEventListener(
    "pointerdown",
    (event) => {
      zone = event.target instanceof Element ? event.target : null;
      pointedAt = performance.now();
    },
    true,
  );
  window.addEventListener(
    "focusin",
    (event) => {
      if (performance.now() - pointedAt < POINTER_FOCUS_MS) return;
      zone = event.target instanceof Element ? event.target : null;
    },
    true,
  );
  Object.defineProperty(window, "__codebotCloseTab", { configurable: true, value: requestCloseTab });
}
