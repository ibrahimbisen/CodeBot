import { directJsonPayloadCodecs } from "./json-payload-codec";

/** The Live Pages of the host's Cloud Sync account, read-only, for the phone. Needs an administrator. */
export const LIVE_PAGES_CAPABILITY = "live-pages-v1";

export const LIVE_PAGES_ROUTES = {
  /** `{}` gives `{ pages, complete }` (the `LivePagesList` of `ipc-live-pages`). */
  list: "/v1/live-pages/list",
  /** `{}` gives `{ text, etag }`: the folders file of the account (`LivePageFoldersFile`). */
  folders: "/v1/live-pages/folders",
  /** `{ path, fileId, version }` gives a `LivePagePreview`. */
  preview: "/v1/live-pages/preview",
  /** `{ path }` gives `{ kind: "app" | "doc", html }`. */
  page: "/v1/live-pages/page",
} as const;

export type LivePagesOperation = keyof typeof LIVE_PAGES_ROUTES;

export const LIVE_PAGES_CODECS = directJsonPayloadCodecs(LIVE_PAGES_ROUTES);
