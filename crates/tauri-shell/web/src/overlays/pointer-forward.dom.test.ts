import { afterEach, describe, expect, it, vi } from "vitest";
import { installPointerForward } from "./pointer-forward";

function tree(): { outer: HTMLElement; inner: HTMLElement; other: HTMLElement } {
  const outer = document.createElement("div");
  const inner = document.createElement("button");
  const other = document.createElement("span");
  outer.append(inner);
  document.body.append(outer, other);
  return { outer, inner, other };
}

function record(elements: HTMLElement[], types: string[]): string[] {
  const seen: string[] = [];
  for (const element of elements) {
    for (const type of types) {
      element.addEventListener(type, (event) => {
        if (event.currentTarget === event.target || !event.bubbles)
          seen.push(`${element.tagName.toLowerCase()}:${type}`);
      });
    }
  }
  return seen;
}

describe("pointer forwarding of the Windows overlay windows", () => {
  afterEach(() => {
    document.body.replaceChildren();
    Reflect.deleteProperty(window, "__codebotOverlayPointer");
    vi.restoreAllMocks();
  });

  it("enters, moves and leaves like a real pointer", () => {
    const { outer, inner, other } = tree();
    const at = vi.fn<(x: number, y: number) => Element | null>(() => inner);
    document.elementFromPoint = at;
    installPointerForward();
    const seen = record(
      [outer, inner, other],
      ["pointerenter", "mouseenter", "mouseover", "mousemove", "mouseleave", "pointerleave"],
    );

    window.__codebotOverlayPointer?.(10, 12, true);
    expect(at).toHaveBeenCalledWith(10, 12);
    expect(seen).toEqual([
      "button:mouseover",
      "div:pointerenter",
      "div:mouseenter",
      "button:pointerenter",
      "button:mouseenter",
      "button:mousemove",
    ]);

    seen.length = 0;
    window.__codebotOverlayPointer?.(11, 12, true);
    expect(seen).toEqual(["button:mousemove"]);

    seen.length = 0;
    at.mockReturnValue(other);
    window.__codebotOverlayPointer?.(40, 12, true);
    expect(seen).toEqual([
      "button:pointerleave",
      "button:mouseleave",
      "div:pointerleave",
      "div:mouseleave",
      "span:mouseover",
      "span:pointerenter",
      "span:mouseenter",
      "span:mousemove",
    ]);

    seen.length = 0;
    window.__codebotOverlayPointer?.(-1, -1, false);
    expect(seen).toEqual(["span:pointerleave", "span:mouseleave"]);
  });

  it("applies the hover rules of the page, also when its window is not the active one", () => {
    const { outer, inner, other } = tree();
    const style = document.createElement("style");
    style.textContent = "@media all { div:hover button { cursor: pointer } }";
    document.head.append(style);
    const media = style.sheet?.cssRules[0];
    const applies = () => {
      const rule = media instanceof CSSMediaRule ? media.cssRules[0] : undefined;
      return rule instanceof CSSStyleRule && inner.matches(rule.selectorText);
    };
    const at = vi.fn<(x: number, y: number) => Element | null>(() => inner);
    document.elementFromPoint = at;
    installPointerForward();
    expect(applies()).toBe(false);

    window.__codebotOverlayPointer?.(10, 12, true);
    expect(applies()).toBe(true);

    at.mockReturnValue(other);
    window.__codebotOverlayPointer?.(40, 12, true);
    expect(applies()).toBe(false);

    at.mockReturnValue(outer);
    window.__codebotOverlayPointer?.(12, 12, true);
    expect(applies()).toBe(true);
    window.__codebotOverlayPointer?.(-1, -1, false);
    expect(applies()).toBe(false);
    style.remove();
  });

  it("gives the events client coordinates", () => {
    const { inner } = tree();
    document.elementFromPoint = () => inner;
    installPointerForward();
    const moves: MouseEvent[] = [];
    inner.addEventListener("mousemove", (event) => moves.push(event));
    window.__codebotOverlayPointer?.(25, 7, true);
    expect(moves).toHaveLength(1);
    expect(moves[0]?.clientX).toBe(25);
    expect(moves[0]?.clientY).toBe(7);
  });
});
