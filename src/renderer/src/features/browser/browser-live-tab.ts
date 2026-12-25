import type { BrowserTab, ServerSummary } from "@codebot/contracts/ipc";
import { serverLacksCapability } from "../servers/server-capabilities";

/** The tab that the live view shows: each tab of another computer, and a tab of this one whose page the app shows itself. */
export function browserLiveTabId(server: ServerSummary | undefined, tab: BrowserTab | undefined): string | null {
  if (server?.kind === "remote") return serverLacksCapability(server, "browser-view") ? null : (tab?.id ?? null);
  return server?.kind === "local" && tab?.hosted === true ? tab.id : null;
}

/** The number of the connection to another computer: the live view starts again with each new one. `null`: no connection. */
export function browserLiveSession(server: ServerSummary | undefined): number | null | undefined {
  if (server?.kind !== "remote") return undefined;
  return server.state === "online" ? (server.connectionSequence ?? 0) : null;
}
