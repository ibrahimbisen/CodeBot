import { afterEach, describe, expect, it, vi } from "vitest";

function chat(): HTMLElement {
  const element = document.createElement("div");
  element.className = "conversation-scroll";
  Object.defineProperty(element, "scrollHeight", { value: 2000, configurable: true });
  Object.defineProperty(element, "clientHeight", { value: 500, configurable: true });
  document.body.append(element);
  return element;
}

describe("scroll position across a window restart", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.resetModules();
    window.localStorage.clear();
    document.body.replaceChildren();
    window.history.replaceState(null, "", "/");
  });

  async function memory() {
    vi.resetModules();
    const { createScrollMemory } = await import("./scroll-memory");
    const scroll = createScrollMemory();
    return { scroll, stop: scroll.watch() };
  }

  async function readUpAndRestart(url: string): Promise<number> {
    vi.useFakeTimers();
    const before = await memory();
    const element = chat();
    before.scroll.show(1);
    element.scrollTop = 400;
    element.dispatchEvent(new Event("scroll"));
    vi.advanceTimersByTime(600);
    before.stop();
    document.body.replaceChildren();

    window.history.replaceState(null, "", url);
    const after = await memory();
    after.scroll.show(1);
    const restored = chat();
    restored.scrollTop = 1500;
    vi.advanceTimersByTime(9000);
    after.stop();
    return restored.scrollTop;
  }

  it("goes back to the place in the chat after a restart of the window", async () => {
    expect(await readUpAndRestart("/?restarted=1")).toBe(400);
  });

  it("does not move the chat at a normal start", async () => {
    expect(await readUpAndRestart("/")).toBe(1500);
  });
});
