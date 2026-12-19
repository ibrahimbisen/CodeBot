import type { LivePage } from "@codebot/contracts/ipc";
import { createSignal } from "solid-js";

/** One place in Live Pages: a folder, or an open page, with the search text and scroll position. */
export interface LivePagesStep {
  folder: string | null;
  /** Folder ids from `folder` up to the top. Used to find the nearest folder that still exists. */
  lineage: readonly string[];
  page: LivePage | null;
  search: string;
  scroll: number;
}

const TRAIL_LIMIT = 50;

export function nearestFolder(step: LivePagesStep, exists: (folderId: string) => boolean): string | null {
  return step.lineage.find(exists) ?? null;
}

/** The steps that back and forward walk through inside Live Pages. */
export function createLivePagesTrail(first: LivePagesStep, same: (a: LivePagesStep, b: LivePagesStep) => boolean) {
  const [state, setState] = createSignal({ steps: [first], index: 0 });

  const current = (): LivePagesStep => {
    const { steps, index } = state();
    return steps[index] ?? first;
  };

  function indexOf(offset: 1 | -1): number {
    const { steps, index } = state();
    const open = steps[index];
    if (!open) return -1;
    for (let next = index + offset; next >= 0 && next < steps.length; next += offset) {
      const step = steps[next];
      if (step && !same(step, open)) return next;
    }
    return -1;
  }

  return {
    current,
    update(patch: Partial<LivePagesStep>): void {
      const { steps, index } = state();
      setState({ steps: steps.map((step, at) => (at === index ? { ...step, ...patch } : step)), index });
    },
    push(step: LivePagesStep): void {
      const { steps, index } = state();
      const next = [...steps.slice(0, index + 1), step].slice(-TRAIL_LIMIT);
      setState({ steps: next, index: next.length - 1 });
    },
    peek: (offset: 1 | -1): LivePagesStep | undefined => state().steps[indexOf(offset)],
    move(offset: 1 | -1): LivePagesStep | undefined {
      const next = indexOf(offset);
      const step = state().steps[next];
      if (step) setState({ steps: state().steps, index: next });
      return step;
    },
  };
}
