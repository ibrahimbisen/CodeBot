import { startsAfterRestart } from "./features/window/restarted-start";

const AT_END_PX = 8;
const RESUME_KEY = "codebot:scroll-resume";
const RESUME_SAVE_MS = 500;
const RESUME_WITHIN_MS = 10 * 60_000;
const RESUME_RETRY_MS = [200, 500, 1000, 1800, 3000, 5000, 8000];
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

function isPosition(value: unknown): value is ScrollPosition {
  return (
    typeof value === "object" &&
    value !== null &&
    "top" in value &&
    "end" in value &&
    typeof value.top === "number" &&
    typeof value.end === "number"
  );
}

function decodeResume(stored: unknown): Map<string, ScrollPosition> {
  if (typeof stored !== "object" || stored === null || !("at" in stored) || !("positions" in stored)) return new Map();
  if (typeof stored.at !== "number" || Date.now() - stored.at > RESUME_WITHIN_MS) return new Map();
  if (!Array.isArray(stored.positions)) return new Map();
  return new Map(
    stored.positions.flatMap((entry: unknown): [string, ScrollPosition][] =>
      Array.isArray(entry) && typeof entry[0] === "string" && isPosition(entry[1]) ? [[entry[0], entry[1]]] : [],
    ),
  );
}

function readResume(): Map<string, ScrollPosition> {
  try {
    return decodeResume(JSON.parse(window.localStorage.getItem(RESUME_KEY) ?? "null"));
  } catch {
    return new Map();
  }
}

export function createScrollMemory() {
  const places = new Map<number, Map<string, ScrollPosition>>();
  let shown = 0;
  let held = false;
  let timers: number[] = [];
  let saveTimer: number | undefined;
  let resume = startsAfterRestart() ? readResume() : new Map<string, ScrollPosition>();

  function saveResume(): void {
    window.clearTimeout(saveTimer);
    saveTimer = undefined;
    try {
      const positions = [...(places.get(shown) ?? [])];
      window.localStorage.setItem(RESUME_KEY, JSON.stringify({ at: Date.now(), positions }));
    } catch {}
  }

  function saveResumeSoon(): void {
    saveTimer ??= window.setTimeout(saveResume, RESUME_SAVE_MS);
  }

  function applyAfterRestart(positions: Map<string, ScrollPosition>): void {
    held = true;
    timers = RESUME_RETRY_MS.map((delay) => window.setTimeout(() => apply(positions), delay));
    timers.push(window.setTimeout(stop, (RESUME_RETRY_MS.at(-1) ?? 0) + 100));
  }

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
    saveResumeSoon();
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
      const first = shown === 0;
      const changed = shown !== id;
      shown = id;
      if (first && resume.size > 0) {
        places.set(id, resume);
        applyAfterRestart(resume);
        resume = new Map();
      } else if (changed && !first) saveResumeSoon();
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
      window.addEventListener("pagehide", saveResume);
      return () => {
        stop();
        window.removeEventListener("pagehide", saveResume);
        window.clearTimeout(saveTimer);
        window.removeEventListener("scroll", note, { capture: true });
        window.removeEventListener("wheel", release, { capture: true });
      };
    },
  };
}
