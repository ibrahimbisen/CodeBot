import { dispatchDrag } from "./drop-paths";

const HELD_EVENTS = ["pointermove", "mousemove", "pointerover", "mouseover", "pointerenter", "mouseenter"] as const;
const AFTER_DRAG_MS = 50;

interface PageDrag {
  source: Element;
  transfer: DataTransfer;
  target: Element | null;
  accepted: boolean;
}

export function needsPageDrags(userAgent: string): boolean {
  return /\bWindows NT\b/u.test(userAgent) && /\bEdg\//u.test(userAgent);
}

function transferCopy(original: DataTransfer | null): DataTransfer {
  const copy = new DataTransfer();
  for (const type of original?.types ?? []) {
    if (type !== "Files") copy.setData(type, original?.getData(type) ?? "");
  }
  if (original) copy.effectAllowed = original.effectAllowed;
  return copy;
}

export function installPageDrags(target: Window = window, userAgent = navigator.userAgent): void {
  if (!target.__TAURI__ || !needsPageDrags(userAgent)) return;
  const page = target.document;
  let drag: PageDrag | null = null;
  let fingerDown = false;
  let endedAt = Number.NEGATIVE_INFINITY;

  const hold = (event: Event): void => {
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  const move = (current: PageDrag, at: MouseEvent): void => {
    const point = { x: at.clientX, y: at.clientY };
    const next = page.elementFromPoint(point.x, point.y);
    if (next !== current.target) {
      if (next) dispatchDrag("dragenter", next, current.transfer, point, current.target);
      if (current.target) dispatchDrag("dragleave", current.target, current.transfer, point, next);
      current.target = next;
    }
    current.accepted = next !== null && !dispatchDrag("dragover", next, current.transfer, point, null);
  };
  const end = (at: { x: number; y: number }, drop: boolean): void => {
    const current = drag;
    if (!current) return;
    drag = null;
    endedAt = performance.now();
    if (current.target) {
      const type = drop && current.accepted ? "drop" : "dragleave";
      dispatchDrag(type, current.target, current.transfer, at, null);
    }
    dispatchDrag("dragend", current.source, current.transfer, at, null);
  };
  const cancel = (): void => end({ x: 0, y: 0 }, false);

  target.addEventListener("pointerdown", (event) => (fingerDown = event.pointerType === "touch"), true);
  target.addEventListener("dragstart", (event) => {
    if (event.defaultPrevented || fingerDown || !(event.target instanceof Element)) return;
    const source = event.target.closest('[draggable="true"]');
    if (!source) return;
    event.preventDefault();
    source.dispatchEvent(new PointerEvent("pointercancel", { bubbles: true, composed: true }));
    drag = { source, transfer: transferCopy(event.dataTransfer), target: null, accepted: false };
  });
  for (const type of HELD_EVENTS) {
    target.addEventListener(
      type,
      (event) => {
        if (!drag) return;
        hold(event);
        if (type !== "pointermove") return;
        if (event.buttons === 0) cancel();
        else move(drag, event);
      },
      true,
    );
  }
  target.addEventListener(
    "pointerup",
    (event) => {
      if (!drag) return;
      hold(event);
      move(drag, event);
      end({ x: event.clientX, y: event.clientY }, true);
    },
    true,
  );
  for (const type of ["mouseup", "click"] as const) {
    target.addEventListener(type, (event) => performance.now() - endedAt < AFTER_DRAG_MS && hold(event), true);
  }
  target.addEventListener("selectstart", (event) => drag && hold(event), true);
  target.addEventListener(
    "keydown",
    (event) => {
      if (!drag) return;
      hold(event);
      if (event.key === "Escape") cancel();
    },
    true,
  );
  target.addEventListener("pointercancel", cancel, true);
  target.addEventListener("blur", (event) => event.target === target && cancel());
}
