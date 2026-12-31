import { AGENT_THREAD_OPENINGS } from "../ipc-agent-thread-opening";
import { adminRoute, empty, fields, type OptionalRouteCodec, oneOf } from "./admin-wire";

export const AGENT_THREAD_OPENING_CAPABILITY = "agent-thread-opening-v1";

export const AGENT_THREAD_OPENING_ROUTES = {
  settings: "/v1/host/agent-thread-opening",
  update: "/v1/admin/host/agent-thread-opening/update",
} as const;

const snapshot = fields({ opening: oneOf(...AGENT_THREAD_OPENINGS) });

export const AGENT_THREAD_OPENING_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [AGENT_THREAD_OPENING_ROUTES.settings, adminRoute(empty, snapshot)],
  [AGENT_THREAD_OPENING_ROUTES.update, adminRoute(snapshot, snapshot)],
]);
