import {
  AGENT_CHECKER_ACTIONS,
  AGENT_CHECKER_END_REASONS,
  AGENT_CHECKER_LIMITS,
  AGENT_CHECKER_STATUSES,
} from "../ipc-agent-checkers";
import {
  adminRoute,
  boolean,
  count,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

export const AGENT_CHECKER_CAPABILITY = "agent-checker-v1";

export const AGENT_CHECKER_ROUTES = {
  list: "/v1/agent-checkers/list",
  start: "/v1/agent-checkers/start",
  control: "/v1/agent-checkers/control",
} as const;

const time = string(64);

const checker = fields({
  id: identifier,
  agentId: identifier,
  message: string(AGENT_CHECKER_LIMITS.message * 4),
  intervalMinutes: count,
  onDone: boolean,
  hours: nullable(count),
  count: nullable(count),
  maxMessages: count,
  sent: count,
  endsAt: time,
  nextAt: nullable(time),
  waiting: boolean,
  status: oneOf(...AGENT_CHECKER_STATUSES),
  endReason: nullable(oneOf(...AGENT_CHECKER_END_REASONS)),
  endedAt: nullable(time),
});

const checkers = fields({ checkers: list(checker, AGENT_CHECKER_LIMITS.listed) });

export const AGENT_CHECKER_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [AGENT_CHECKER_ROUTES.list, adminRoute(fields({ agentId: identifier }), checkers)],
  [
    AGENT_CHECKER_ROUTES.start,
    adminRoute(
      fields(
        {
          agentId: identifier,
          message: string(AGENT_CHECKER_LIMITS.message),
          intervalMinutes: count,
          onDone: boolean,
        },
        { hours: count, count },
      ),
      checkers,
    ),
  ],
  [
    AGENT_CHECKER_ROUTES.control,
    adminRoute(
      fields({ agentId: identifier, checkerId: identifier, action: oneOf(...AGENT_CHECKER_ACTIONS) }),
      checkers,
    ),
  ],
]);
