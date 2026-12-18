import {
  type AdminDecoder,
  adminRoute,
  boolean,
  count,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

export const LIVE_ACTIVITY_PUSH_CAPABILITY = "live-activity-push-v1";

export const LIVE_ACTIVITY_PUSH_ROUTES = {
  register: "/v1/live-activity/registration",
  remove: "/v1/live-activity/registration/remove",
  /** The computer of this host as the summary Live Activity shows it: the phone app reads it while it is open. */
  computer: "/v1/live-activity/computer",
} as const;

/** The status of a dev server that the Live Activity shows. A stopped or exited server is not listed. */
export const LIVE_ACTIVITY_SERVER_STATUSES = ["starting", "running", "failed"] as const;
export type LiveActivityServerStatus = (typeof LIVE_ACTIVITY_SERVER_STATUSES)[number];

/** One working agent of a computer. */
export interface LiveActivityComputerAgent {
  /** The agent ID on its host. */
  id: string;
  name: string;
  /**
   * The link that opens the agent in the phone app is `codebot://live-activity?server=<computer id>&agent=<id>`
   * (`liveActivityAgentUrl`). It is not in the payload: it would use 100 bytes for each agent.
   */
  /** The file name of the avatar in the shared folder of the widget, like `avatar` of the props. Empty: none. */
  avatar: string;
  /** What the agent does now. Empty: unknown. */
  task: string;
  /** When the agent started to work, in seconds since 1970. 0: unknown. */
  startedAt: number;
  /** The running subagents. */
  subagents: number;
}

/** One dev server of a computer. */
export interface LiveActivityComputerServer {
  name: string;
  status: LiveActivityServerStatus;
  /** The first port that the server listens on. 0: none known yet. */
  port: number;
}

/** One computer (one CodeBot host) with its working agents and its dev servers. The lists are capped. */
export interface LiveActivityComputer {
  /** The ID of the host: the same on every update. */
  id: string;
  /** The name of the computer on the phone, such as "MacBook Pro". */
  name: string;
  agents: LiveActivityComputerAgent[];
  /** All working agents of this computer: `agentCount - agents.length` agents are not listed. */
  agentCount: number;
  /** The running subagents of all working agents of this computer, the agents that are not listed included. */
  subagentCount: number;
  servers: LiveActivityComputerServer[];
  /** All dev servers of this computer that are starting, running or failed. */
  serverCount: number;
}

export const LIVE_ACTIVITY_COMPUTER_LIMITS = {
  /** The computers in one activity. */
  computers: 3,
  /** The agents in all computers together: the layout shows 5 rows at most. The counts stay the real totals. */
  agents: 5,
  /** The dev servers in all computers together: a header shows 3 at most with 1 or 2 computers, else 2. */
  servers: 6,
  /** The agents of one computer (the layout shows 5 rows of one computer at most). */
  perComputerAgents: 5,
  /** The dev servers of one computer . */
  perComputerServers: 3,
  computerName: 30,
  agentName: 24,
  task: 60,
  serverName: 24,
} as const;

export interface LiveActivityPushRegistration {
  serverId: string;
  token: string;
  environment: "production" | "development";
  secret: string;
  locale: string;
  away: boolean;
  photos: Array<{ agentId: string; file: string }>;
  /** The modes "Everything working" and "One server": the host sends the summary of its working agents, not one agent. */
  summary?: boolean;
  /** The name of this server on the phone, for the summary. */
  serverName?: string;
  /** How many computers (servers) the phone shows. Above 1, the host marks its pushes as `computersPartial`. */
  computerCount?: number;
}

export interface LiveActivityComputerRequest {
  /** The ID of this server on the phone: the ID of the computer. */
  serverId: string;
  /** The name of this server on the phone. */
  serverName: string;
  locale: string;
}

export interface LiveActivityComputerResponse {
  /** `null`: this host has no working agent and no dev server to show. */
  computer: LiveActivityComputer | null;
}

const pattern =
  (expression: RegExp, maximum: number): AdminDecoder =>
  (value) => {
    const text = string(maximum)(value);
    if (typeof text !== "string" || !expression.test(text)) throw new Error("Invalid Live Activity value.");
    return text;
  };

const pushToken = pattern(/^(?:[0-9a-f]{2}){8,256}$/u, 512);
const secret = pattern(/^[A-Za-z0-9_-]{43}$/u, 43);
const computerAgent = fields({
  id: identifier,
  name: string(80),
  avatar: string(512),
  task: string(300),
  startedAt: count,
  subagents: count,
});
const computerServer = fields({ name: string(80), status: oneOf(...LIVE_ACTIVITY_SERVER_STATUSES), port: count });
const computer = fields({
  id: identifier,
  name: string(80),
  agents: list(computerAgent, 20),
  agentCount: count,
  subagentCount: count,
  servers: list(computerServer, 20),
  serverCount: count,
});
const photoFile = pattern(/^avatar-[A-Za-z0-9_-]+\.(?:png|jpg|webp)$/u, 512);

export const LIVE_ACTIVITY_PUSH_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    LIVE_ACTIVITY_PUSH_ROUTES.register,
    adminRoute(
      fields(
        {
          serverId: identifier,
          token: pushToken,
          environment: oneOf("production", "development"),
          secret,
          locale: string(35),
          away: boolean,
          photos: list(fields({ agentId: identifier, file: photoFile }), 500),
        },
        { summary: boolean, serverName: string(60), computerCount: count },
      ),
      empty,
    ),
  ],
  [LIVE_ACTIVITY_PUSH_ROUTES.remove, adminRoute(empty, empty)],
  [
    LIVE_ACTIVITY_PUSH_ROUTES.computer,
    adminRoute(
      fields({ serverId: identifier, serverName: string(60), locale: string(35) }),
      fields({ computer: nullable(computer) }),
    ),
  ],
]);
