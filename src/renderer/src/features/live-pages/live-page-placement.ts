import type { LivePageBounds } from "@codebot/contracts/ipc";

const WATCH_MS = 600;
const UNCOVER_DELAY_MS = 120;
const TOAST_GAP = 8;
const MIN_HEIGHT = 120;

const OVERLAYS = [
  '[role="dialog"]',
  '[role="alertdialog"]',
  '[role="menu"]',
  '[role="listbox"]',
  "[data-popper-positioner]",
  ".ui-dialog-overlay",
  ".app-loading",
  ".agent-dock:has([data-open]) .agent-dock-panel",
].join(", ");
// A tooltip is small and goes away when the pointer moves. It must not hide the page (the page header's tooltips touch
// the page area, so the whole page went blank on hover).
const TOOLTIPS = '[role="tooltip"], [data-popper-positioner]:has(> [role="tooltip"])';
const TOASTS = '[data-sonner-toast]:not([data-removed="true"])';
const COVERED_PANES = ".app-frame-panes";
const WATCHED_ATTRIBUTES = ["data-open", "data-expanded", "data-mounted", "data-removed", "data-visible"];

export interface LivePagePlacementTracker {
  setShown: (shown: boolean) => void;
  resend: () => void;
  stop: () => void;
}

function isDrawn(element: Element): boolean {
  return element.checkVisibility({ visibilityProperty: true });
}

function overlaps(a: DOMRect, b: DOMRect): boolean {
  return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

function coveredByAnother(surface: HTMLElement, area: DOMRect): boolean {
  const top = document.elementFromPoint?.(area.left + area.width / 2, area.top + area.height / 2);
  return Boolean(top) && !surface.contains(top ?? null) && !top?.closest(`${TOOLTIPS}, ${TOASTS}`);
}

function freeBounds(surface: HTMLElement, inPanel: boolean): LivePageBounds | null {
  const area = surface.getBoundingClientRect();
  if (area.width < 1 || area.height < 1) return null;
  if (inPanel && (!isDrawn(surface) || coveredByAnother(surface, area))) return null;
  for (const overlay of document.querySelectorAll(OVERLAYS)) {
    if (overlay.matches(TOOLTIPS) || !overlaps(overlay.getBoundingClientRect(), area)) continue;
    if ((inPanel || !overlay.closest(COVERED_PANES)) && isDrawn(overlay)) return null;
  }
  let top = area.top;
  for (const toast of document.querySelectorAll(TOASTS)) {
    const rect = toast.getBoundingClientRect();
    if (overlaps(rect, area) && isDrawn(toast)) top = Math.max(top, rect.bottom + TOAST_GAP);
  }
  const height = area.bottom - top;
  if (top > area.top && height < MIN_HEIGHT) return null;
  return { x: area.left, y: top, width: area.width, height };
}

function sameBounds(a: LivePageBounds | null | undefined, b: LivePageBounds | null): boolean {
  if (!a || !b) return a === b;
  return a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height;
}

export function trackLivePagePlacement(
  surface: HTMLElement,
  place: (bounds: LivePageBounds | null) => void,
  { inPanel = false }: { inPanel?: boolean } = {},
): LivePagePlacementTracker {
  let shown = false;
  let sent: LivePageBounds | null | undefined;
  let frame: number | undefined;
  let watchUntil = 0;
  let coveredAt = Number.NEGATIVE_INFINITY;

  const send = (bounds: LivePageBounds | null) => {
    if (sameBounds(sent, bounds)) return;
    sent = bounds;
    place(bounds);
  };
  const schedule = () => {
    if (frame === undefined) frame = requestAnimationFrame(check);
  };
  const check = () => {
    frame = undefined;
    const now = performance.now();
    const free = shown && surface.isConnected ? freeBounds(surface, inPanel) : null;
    if (shown && free === null) coveredAt = now;
    const settling = free !== null && now - coveredAt < UNCOVER_DELAY_MS;
    send(settling ? null : free);
    if (settling || now < watchUntil) schedule();
  };
  const watch = () => {
    if (!shown) return;
    watchUntil = performance.now() + WATCH_MS;
    schedule();
  };
  const resend = () => {
    sent = undefined;
    watch();
  };

  const mutations = new MutationObserver((records) => {
    if (inPanel || records.some(({ target }) => !(target instanceof Element && target.closest(COVERED_PANES)))) watch();
  });
  mutations.observe(document.body, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: WATCHED_ATTRIBUTES,
  });
  const sizes = new ResizeObserver(watch);
  sizes.observe(surface);
  const listeners = new AbortController();
  window.addEventListener("resize", resend, { signal: listeners.signal });
  document.addEventListener("scroll", watch, { capture: true, passive: true, signal: listeners.signal });
  document.addEventListener("transitionend", watch, { signal: listeners.signal });

  return {
    setShown: (next) => {
      shown = next;
      if (next) watch();
      else send(null);
    },
    resend,
    stop: () => {
      shown = false;
      mutations.disconnect();
      sizes.disconnect();
      listeners.abort();
      if (frame !== undefined) cancelAnimationFrame(frame);
      frame = undefined;
      send(null);
    },
  };
}
