export interface PathSample {
  at: number;
  pairId: string | null;
  bytesReceived: number;
}

export interface PathCheck {
  rttMs: number | null;
  fresh: boolean;
  limitMs: number;
}

export type PathVerdict = "alive" | "silent" | "dead";

export const PATH_CHECK_INTERVAL_MS = 1_000;
export const SILENT_PATH_DEAD_MS = 20_000;
export const SLOW_ANSWER_LIMIT_MS = 60_000;
const ANSWER_RTT_FACTOR = 3;
const ANSWER_MARGIN_MS = 500;
const MIN_SILENCE_MS = 4_000;
const MAX_SILENCE_MS = 10_000;

function lastSignOfLife(samples: readonly PathSample[]): number {
  let last = samples[0]?.at ?? 0;
  let previous: PathSample | null = null;
  for (const sample of samples) {
    if (sample.pairId === null) continue;
    if (previous) {
      const before = sample.pairId === previous.pairId ? previous.bytesReceived : 0;
      if (sample.bytesReceived > before) last = sample.at;
    }
    previous = sample;
  }
  return last;
}

function repairAfterMs({ rttMs, fresh }: PathCheck): number {
  if (fresh) return MAX_SILENCE_MS;
  if (rttMs === null) return MIN_SILENCE_MS;
  return Math.min(MAX_SILENCE_MS, Math.max(MIN_SILENCE_MS, ANSWER_RTT_FACTOR * rttMs + ANSWER_MARGIN_MS));
}

export function judgePath(check: PathCheck, samples: readonly PathSample[]): PathVerdict {
  const first = samples[0];
  const now = samples.at(-1);
  if (!first || !now) return "alive";
  const silentMs = now.at - lastSignOfLife(samples);
  if (silentMs >= Math.min(SILENT_PATH_DEAD_MS, check.limitMs)) return "dead";
  if (now.at - first.at >= SLOW_ANSWER_LIMIT_MS) return "dead";
  return silentMs >= repairAfterMs(check) ? "silent" : "alive";
}
