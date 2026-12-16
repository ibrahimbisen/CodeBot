import type { CodeBotDesktopApi, LivePage, LivePagePreview } from "@codebot/contracts/ipc";
import { createSignal } from "solid-js";

const MAX_REQUESTS = 4;
const MAX_KEPT = 48;
const SCROLL_REST_MS = 120;

interface LivePagePreviewEntry {
  version: string;
  preview: LivePagePreview;
}

export interface LivePagePreviewsController {
  entry: (page: LivePage) => LivePagePreviewEntry | undefined;
  show: (page: LivePage) => () => void;
  refresh: (pages: readonly LivePage[]) => void;
  retry: (page: LivePage) => void;
  dispose: () => void;
}

export function livePageVersion({ fileId, version }: LivePage): string {
  return `${fileId}\n${version}`;
}

export function createLivePagePreviews(request: CodeBotDesktopApi["livePages"]["preview"]): LivePagePreviewsController {
  const [entries, setEntries] = createSignal<ReadonlyMap<string, LivePagePreviewEntry>>(new Map());
  const visible = new Map<string, LivePage>();
  const requested = new Map<string, string>();
  let current: ReadonlyMap<string, LivePagePreviewEntry> = new Map();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let started = false;
  let disposed = false;

  function publish(next: ReadonlyMap<string, LivePagePreviewEntry>): void {
    current = next;
    setEntries(() => next);
  }

  function schedule(): void {
    clearTimeout(timer);
    if (!disposed) timer = setTimeout(startRequests, started ? SCROLL_REST_MS : 0);
  }

  function startRequests(): void {
    started = visible.size > 0;
    for (const page of visible.values()) {
      if (disposed || requested.size >= MAX_REQUESTS) return;
      if (requested.has(page.path) || current.get(page.path)?.version === livePageVersion(page)) continue;
      void load(page);
    }
  }

  async function load(page: LivePage, retry = false): Promise<void> {
    const version = livePageVersion(page);
    requested.set(page.path, version);
    let preview: LivePagePreview;
    try {
      const input = { path: page.path, fileId: page.fileId, version: page.version };
      preview = await request(retry ? { ...input, retry } : input);
    } catch {
      preview = { kind: "unavailable", reason: "failed" };
    }
    if (requested.get(page.path) === version) requested.delete(page.path);
    if (disposed) return;
    keep(page.path, { version, preview });
    startRequests();
  }

  function keep(path: string, entry: LivePagePreviewEntry): void {
    const next = new Map(current);
    next.delete(path);
    next.set(path, entry);
    for (const known of next.keys()) {
      if (next.size <= MAX_KEPT) break;
      if (!visible.has(known)) next.delete(known);
    }
    publish(next);
  }

  return {
    entry: (page) => entries().get(page.path),
    show: (page) => {
      visible.set(page.path, page);
      schedule();
      return () => {
        if (visible.get(page.path) === page) visible.delete(page.path);
      };
    },
    refresh: (pages) => {
      const paths = new Set(pages.map(({ path }) => path));
      const next = new Map<string, LivePagePreviewEntry>();
      for (const [path, entry] of current)
        if (paths.has(path) && entry.preview.kind !== "unavailable") next.set(path, entry);
      if (next.size !== current.size) publish(next);
      schedule();
    },
    retry: (page) => {
      if (disposed || requested.has(page.path)) return;
      const next = new Map(current);
      next.delete(page.path);
      publish(next);
      void load(page, true);
    },
    dispose: () => {
      disposed = true;
      clearTimeout(timer);
      visible.clear();
    },
  };
}
