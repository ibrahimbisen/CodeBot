import { adminRoute, empty, fields, identifier, type OptionalRouteCodec } from "./admin-wire";

export const BROWSER_VIEW_FILES_CAPABILITY = "browser-view-files-v1";

export const BROWSER_VIEW_FILES_ROUTES = {
  send: "/v1/browser/view/files",
} as const;

export const BROWSER_VIEW_FILES_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [BROWSER_VIEW_FILES_ROUTES.send, adminRoute(empty, fields({ id: identifier }))],
]);
