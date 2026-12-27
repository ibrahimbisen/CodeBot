import { adminRoute, empty, fields, identifier, list, type OptionalRouteCodec } from "./admin-wire";

export const AGENT_BACKGROUND_STOP_CAPABILITY = "agent-background-stop-v1";

/** Stops background commands of an agent of this computer for a member of a joined computer. */
export const AGENT_BACKGROUND_STOP_ROUTES = { stop: "/v1/agent-background/stop" } as const;

export const AGENT_BACKGROUND_STOP_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    AGENT_BACKGROUND_STOP_ROUTES.stop,
    adminRoute(fields({ agentId: identifier, taskIds: list(identifier, 24) }), empty),
  ],
]);
