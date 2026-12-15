// An in-process fixed-window rate limit with the interface of a Cloudflare rate limit binding. One account service
// process serves the home stack, so the counts in memory are the counts of the service; a restart clears them.

const MAXIMUM_KEYS = 50_000;

export class MemoryRateLimit implements RateLimit {
  readonly #limit: number;
  readonly #periodMs: number;
  readonly #now: () => number;
  readonly #windows = new Map<string, { start: number; count: number }>();

  constructor(options: { limit: number; periodSeconds: number; now?: () => number }) {
    this.#limit = options.limit;
    this.#periodMs = options.periodSeconds * 1_000;
    this.#now = options.now ?? Date.now;
  }

  async limit(options: RateLimitOptions): Promise<RateLimitOutcome> {
    const now = this.#now();
    const start = Math.floor(now / this.#periodMs) * this.#periodMs;
    const window = this.#windows.get(options.key);
    if (!window || window.start !== start) {
      if (this.#windows.size >= MAXIMUM_KEYS) this.#prune(start);
      this.#windows.set(options.key, { start, count: 1 });
      return { success: this.#limit >= 1 };
    }
    window.count += 1;
    return { success: window.count <= this.#limit };
  }

  #prune(current: number): void {
    for (const [key, window] of this.#windows) if (window.start !== current) this.#windows.delete(key);
    if (this.#windows.size >= MAXIMUM_KEYS) this.#windows.clear();
  }
}
