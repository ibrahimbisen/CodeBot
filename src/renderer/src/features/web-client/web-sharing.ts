import { decodeHostBorrowOverview, decodeHostBorrowStatus, decodeHostBorrowStopResult } from "@codebot/contracts/ipc";
import { HOST_BORROW_ROUTES } from "@codebot/contracts/team-protocol/host-borrow-v1";
import type { TeamApiRequest } from "@codebot/team-client/team-api-requests";
import type { ServerSharingOptions } from "../servers/ServerSharingPanel";
import { webProviderRelay } from "./web-provider-relay";

export function webSharingOptions(request: (serverId?: string) => TeamApiRequest): ServerSharingOptions {
  return {
    calls: {
      getStatus: (serverId) => request(serverId)("POST", HOST_BORROW_ROUTES.status, decodeHostBorrowStatus, {}),
      setPool: ({ provider, enabled, rule }, serverId) =>
        request(serverId)("POST", HOST_BORROW_ROUTES.pool, decodeHostBorrowStatus, { provider, enabled, rule }),
      removeAccount: ({ provider, accountId }, serverId) =>
        request(serverId)("POST", HOST_BORROW_ROUTES.remove, decodeHostBorrowStatus, { provider, accountId }),
      getOverview: (serverId) => request(serverId)("POST", HOST_BORROW_ROUTES.overview, decodeHostBorrowOverview, {}),
      setSettings: ({ mode, idleMinutes, hours, fallback }, serverId) =>
        request(serverId)("POST", HOST_BORROW_ROUTES.update, decodeHostBorrowOverview, {
          mode,
          idleMinutes,
          hours: hours && { start: hours.start, end: hours.end },
          fallback,
        }),
      stopAll: (serverId) => request(serverId)("POST", HOST_BORROW_ROUTES.stopAll, decodeHostBorrowStopResult, {}),
    },
    signIn: webProviderRelay(
      request,
      () => null,
      () => null,
    ),
  };
}
