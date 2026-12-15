import type { LivePage, LivePagePhase } from "@codebot/contracts/ipc";
import type { AppFormat, AppTextKey } from "@codebot/i18n";
import { timeAgo } from "@codebot/ui/features/crm/crm-model";

export const LIVE_PAGE_FILTERS = ["all", "mine", "shared"] as const;
export type LivePageFilter = (typeof LIVE_PAGE_FILTERS)[number];

export const LIVE_PAGE_SORTS = ["newest", "name"] as const;
export type LivePageSort = (typeof LIVE_PAGE_SORTS)[number];

export interface LivePageQuery {
  search: string;
  filter: LivePageFilter;
  sort: LivePageSort;
  folder: string | null;
}

export const LIVE_PAGE_FILTER_LABEL = {
  all: "livePages.filter.all",
  mine: "livePages.filter.mine",
  shared: "livePages.filter.shared",
} as const satisfies Record<LivePageFilter, AppTextKey>;

export const LIVE_PAGE_SORT_LABEL = {
  newest: "livePages.sort.newest",
  name: "livePages.sort.name",
} as const satisfies Record<LivePageSort, AppTextKey>;

export const LIVE_PAGE_PHASE_LABEL = {
  loading: "livePages.phase.loading",
  live: "livePages.phase.live",
  saving: "livePages.phase.saving",
  saved: "livePages.phase.saved",
  updating: "livePages.phase.updating",
  "update-waiting": "livePages.phase.updateWaiting",
  "read-only": "livePages.phase.readOnly",
  unreadable: "livePages.phase.unreadable",
  "unknown-format": "livePages.phase.unknownFormat",
  offline: "livePages.phase.offline",
  "offline-changes": "livePages.phase.offlineChanges",
  missing: "livePages.phase.missing",
  "too-large": "livePages.phase.tooLarge",
  crashed: "livePages.phase.crashed",
  "signed-out": "livePages.phase.signedOut",
  failed: "livePages.phase.failed",
} as const satisfies Record<LivePagePhase, AppTextKey>;

type LivePageTone = "quiet" | "good" | "warning" | "danger";

export const LIVE_PAGE_PHASE_TONE = {
  loading: "quiet",
  live: "good",
  saving: "quiet",
  saved: "good",
  updating: "quiet",
  "update-waiting": "warning",
  "read-only": "quiet",
  unreadable: "danger",
  "unknown-format": "danger",
  offline: "warning",
  "offline-changes": "warning",
  missing: "danger",
  "too-large": "danger",
  crashed: "danger",
  "signed-out": "danger",
  failed: "danger",
} as const satisfies Record<LivePagePhase, LivePageTone>;

export type LivePageBlock = "empty" | "always";

export const LIVE_PAGE_PHASE_BLOCK = {
  loading: null,
  live: null,
  saving: null,
  saved: null,
  updating: null,
  "update-waiting": null,
  "read-only": null,
  unreadable: "empty",
  "unknown-format": "empty",
  offline: null,
  "offline-changes": null,
  missing: "empty",
  "too-large": "empty",
  crashed: "always",
  "signed-out": "empty",
  failed: "always",
} as const satisfies Record<LivePagePhase, LivePageBlock | null>;

export function livePageHasContent(phase: LivePagePhase): boolean {
  return phase !== "loading" && LIVE_PAGE_PHASE_BLOCK[phase] === null;
}

export function searchLivePages(pages: readonly LivePage[], search: string, locale: string): readonly LivePage[] {
  const wanted = search.trim().toLocaleLowerCase(locale);
  if (wanted === "") return pages;
  return pages.filter(
    (page) =>
      page.name.toLocaleLowerCase(locale).includes(wanted) ||
      (!page.mine && page.ownerName.toLocaleLowerCase(locale).includes(wanted)),
  );
}

export function filterLivePages(pages: readonly LivePage[], filter: LivePageFilter): readonly LivePage[] {
  if (filter === "all") return pages;
  return pages.filter((page) => page.mine === (filter === "mine"));
}

export function sortLivePages(pages: readonly LivePage[], sort: LivePageSort, locale: string): LivePage[] {
  const names = new Intl.Collator(locale, { numeric: true, sensitivity: "base" });
  const byName = (a: LivePage, b: LivePage) => names.compare(a.name, b.name) || a.path.localeCompare(b.path);
  if (sort === "name") return [...pages].sort(byName);
  return [...pages].sort((a, b) => b.modifiedAt - a.modifiedAt || byName(a, b));
}

const RELATIVE_DAYS = 30;
const DAY_MS = 86_400_000;

export function livePageTime(page: LivePage, now: number, locale: string, format: AppFormat): string {
  if (!Number.isFinite(page.modifiedAt) || page.modifiedAt <= 0) return "";
  const modified = new Date(page.modifiedAt);
  if (now - page.modifiedAt < RELATIVE_DAYS * DAY_MS) return timeAgo(locale, modified.toISOString(), now);
  return format.date(modified, { day: "numeric", month: "short", year: "numeric" });
}
