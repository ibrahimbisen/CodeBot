const AT_END_PX = 8;
const RETRY_MS = [0, 60, 160, 320, 600, 1000, 1500];
const SKIPPED = ".sidebar, .window-rail, .side-panel-tabs, .agent-threads-tabs, [role=dialog], [role=menu]";

interface ScrollPosition {
  top: number;
  end: number;
}

function scrollKey(element: Element): string | null {
  const name = element.classList.item(0);
  if (!name || element.closest(SKIPPED)) return null;
  const index = [...document.getElementsByClassName(name)].indexOf(element);
  return `${name}:${index}`;
}

function scrollElement(key: string): Element | undefined {
  const at = key.lastIndexOf(":");
  return document.getElementsByClassName(key.slice(0, at))[Number(key.slice(at + 1))];
}

export function createScrollMemory() {
  const places = new Map<number, Map<string, ScrollPosition>>();
  let shown = 0;
  let held = false;
  let timers: number[] = [];

  function stop(): void {
    for (const timer of timers) window.clearTimeout(timer);
    timers = [];
    held = false;
  }

  function note(event: Event): void {
    const element = event.target;
    if (held || !shown || !(element instanceof Element)) return;
    const key = scrollKey(element);
    if (!key) return;
    const positions = places.get(shown) ?? new Map<string, ScrollPosition>();
    positions.set(key, {
      top: element.scrollTop,
      end: element.scrollHeight - element.clientHeight - element.scrollTop,
    });
    places.set(shown, positions);
  }

  function apply(positions: Map<string, ScrollPosition>): void {
    for (const [key, position] of positions) {
      const element = scrollElement(key);
      if (!element || position.end <= AT_END_PX) continue;
      const fromEnd = element.scrollHeight - element.clientHeight - position.end;
      const top = key.startsWith("conversation") || key.startsWith("chat") ? fromEnd : position.top;
      if (Math.abs(element.scrollTop - top) > 1) element.scrollTop = top;
    }
  }

  return {
    show(id: number): void {
      shown = id;
    },
    hold(): void {
      stop();
      held = true;
    },
    restore(id: number): void {
      stop();
      const positions = places.get(id);
      if (!positions) return;
      held = true;
      timers = RETRY_MS.map((delay) => window.setTimeout(() => apply(positions), delay));
      timers.push(window.setTimeout(() => stop(), (RETRY_MS.at(-1) ?? 0) + 100));
    },
    watch(): () => void {
      const release = () => {
        if (timers.length > 0) stop();
      };
      window.addEventListener("scroll", note, { capture: true, passive: true });
      window.addEventListener("wheel", release, { capture: true, passive: true });
      return () => {
        stop();
        window.removeEventListener("scroll", note, { capture: true });
        window.removeEventListener("wheel", release, { capture: true });
      };
    },
  };
}
