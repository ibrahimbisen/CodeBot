import type { AgentRuntimeSnapshot } from "@codebot/contracts/ipc";
import {
  LIVE_ACTIVITY_COMPUTER_LIMITS,
  type LiveActivityComputer,
} from "@codebot/contracts/team-protocol/live-activity-push-v1";
import type { MobileTranslate } from "@codebot/i18n/mobile";
import { type AgentLiveActivityProps, LIVE_ACTIVITY_LIST_URL } from "./live-activity-props";

/** One agent that works now, with the subagents that run for it. */
export interface LiveActivitySummaryAgent {
  /** The agent ID of the host. The phone does not need it. */
  id?: string;
  name: string;
  subagents: number;
}

/** One server (a computer) with the agents that work on it. */
export interface LiveActivitySummaryServer {
  /** The server ID. It is the ID of the computer in `computers`. */
  id?: string;
  name: string;
  agents: readonly LiveActivitySummaryAgent[];
}

export type LiveActivitySummaryScope = "all" | "server";

const SUMMARY_ROWS = 3;
const NAME_LIMIT = 40;
const SERVER_LIMIT = 30;
const WORKING_TINT = "#0A84FF";
const IDLE_TINT = "#8E8E93";

/**
 * The Live Activity of the modes "Everything working" and "One server". It counts the working agents, their running
 * subagents and the servers that work, and lists the first agents with their server. Without a working agent, `idle`
 * decides: `"idle"` gives the "All idle" state and `"end"` gives `null` (the activity ends).
 */
export function liveActivitySummaryProps(
  servers: readonly LiveActivitySummaryServer[],
  options: {
    t: MobileTranslate;
    scope: LiveActivitySummaryScope;
    idle: "idle" | "end";
    /**
     * The computers with their agents and dev servers (the host builds them, see `capLiveActivityComputers`). Without
     * them the props have no `computers` field, as an older Mac app sends them.
     */
    computers?: readonly LiveActivityComputer[];
    /** The phone shows more computers than `computers` has: only for a push from one host. */
    partial?: boolean;
  },
): AgentLiveActivityProps | null {
  const { t, scope } = options;
  const working = servers.filter((server) => server.agents.length > 0);
  const agentCount = working.reduce((sum, server) => sum + server.agents.length, 0);
  const subagentCount = working.reduce(
    (sum, server) => sum + server.agents.reduce((inner, agent) => inner + agent.subagents, 0),
    0,
  );
  const label =
    scope === "server" ? limit(servers[0]?.name ?? "", SERVER_LIMIT) : t("mobile.liveActivity.summary.label");
  const base = {
    mode: "working" as const,
    footer: "",
    detailLines: 2,
    detailMarkdown: false,
    avatar: "",
    tapUrl: LIVE_ACTIVITY_LIST_URL,
    buttons: [],
    agents: [],
    agentCount: 0,
    listUrl: LIVE_ACTIVITY_LIST_URL,
    moreLabel: "",
    appName: t("mobile.liveActivity.appName"),
    staleLabel: t("mobile.liveActivity.stale.label"),
    staleDetail: t("mobile.liveActivity.stale.detail"),
  };
  const computers = options.computers && capLiveActivityComputers(options.computers);
  const withComputers = computers
    ? {
        computers: computers.computers,
        ...(computers.more > 0
          ? {
              computersMore: computers.more,
              computersMoreAgents: computers.moreAgents,
              computersMoreServers: computers.moreServers,
              computersMoreSubagents: computers.moreSubagents,
            }
          : {}),
        ...(options.partial ? { computersPartial: true } : {}),
      }
    : {};
  if (agentCount === 0) {
    if (options.idle === "end") return null;
    return {
      ...base,
      ...withComputers,
      label: label || t("mobile.liveActivity.summary.label"),
      symbol: "checkmark.circle.fill",
      tint: IDLE_TINT,
      title: t("mobile.liveActivity.summary.idle"),
      detail: t("mobile.liveActivity.summary.idleDetail"),
      compact: "0",
      compactTint: IDLE_TINT,
      rows: [],
    };
  }
  const only = agentCount === 1 ? working[0] : undefined;
  const details = [
    only ? `${limit(only.agents[0]?.name ?? "", NAME_LIMIT)} · ${limit(only.name, SERVER_LIMIT)}` : "",
    subagentCount > 0 ? t("mobile.liveActivity.summary.subagents", { count: subagentCount }) : "",
    scope === "all" && !only ? t("mobile.liveActivity.summary.servers", { count: working.length }) : "",
  ].filter((part) => part !== "");
  const several = working.length > 1;
  const rows = working
    .flatMap((server) =>
      server.agents.map((agent) => ({
        name: limit(agent.name, NAME_LIMIT),
        text: [
          several || scope === "all" ? limit(server.name, SERVER_LIMIT) : "",
          agent.subagents > 0 ? t("mobile.liveActivity.summary.subagents", { count: agent.subagents }) : "",
        ]
          .filter((part) => part !== "")
          .join(" · "),
      })),
    )
    .slice(0, SUMMARY_ROWS);
  return {
    ...base,
    ...withComputers,
    label,
    symbol: "sparkles",
    tint: WORKING_TINT,
    title: t("mobile.liveActivity.summary.agents", { count: agentCount }),
    detail: details.join(" · "),
    compact: String(agentCount),
    compactTint: "#FFFFFF",
    rows,
  };
}

/**
 * The computers of one activity, capped to `LIVE_ACTIVITY_COMPUTER_LIMITS`: a computer with a working agent or a
 * dev server comes first (the one with the longest running agent first), at most 3 computers are listed, and the agents and the
 * servers share their totals (9 agents, 10 servers) between the computers, one by one in turn. The counts of a computer
 * stay the real totals, so the layout can write "+2 more". `more` is the number of computers that are not listed.
 */
export function capLiveActivityComputers(computers: readonly LiveActivityComputer[]): {
  computers: LiveActivityComputer[];
  more: number;
  moreAgents: number;
  moreServers: number;
  moreSubagents: number;
} {
  const limits = LIVE_ACTIVITY_COMPUTER_LIMITS;
  const active = computers
    .filter((computer) => computer.agentCount > 0 || computer.serverCount > 0)
    .sort((a, b) => oldestStart(a) - oldestStart(b) || a.name.localeCompare(b.name));
  const listed = active.slice(0, limits.computers);
  const hidden = active.slice(limits.computers);
  const agents = shares(
    listed.map((computer) => Math.min(computer.agents.length, limits.perComputerAgents)),
    limits.agents,
  );
  const servers = shares(
    listed.map((computer) => Math.min(computer.servers.length, limits.perComputerServers)),
    limits.servers,
  );
  return {
    computers: listed.map((computer, index) => ({
      ...computer,
      name: limit(computer.name, SERVER_LIMIT),
      agents: computer.agents.slice(0, agents[index]),
      servers: computer.servers.slice(0, servers[index]),
    })),
    more: hidden.length,
    moreAgents: hidden.reduce((sum, computer) => sum + computer.agentCount, 0),
    moreServers: hidden.reduce((sum, computer) => sum + computer.serverCount, 0),
    moreSubagents: hidden.reduce((sum, computer) => sum + computer.subagentCount, 0),
  };
}

/** The start of the longest running agent of a computer. A computer without a known start goes last. */
function oldestStart(computer: LiveActivityComputer): number {
  const starts = computer.agents.map((agent) => agent.startedAt).filter((start) => start > 0);
  return starts.length > 0 ? Math.min(...starts) : Number.MAX_SAFE_INTEGER;
}

/** Gives each wish one by one in turn until `total` is used: `[4, 4, 4]` of 7 gives `[3, 2, 2]`. */
function shares(wishes: readonly number[], total: number): number[] {
  const given = wishes.map(() => 0);
  let left = total;
  for (let progress = true; progress && left > 0; ) {
    progress = false;
    for (const [index, wish] of wishes.entries()) {
      if (left > 0 && (given[index] ?? 0) < wish) {
        given[index] = (given[index] ?? 0) + 1;
        left -= 1;
        progress = true;
      }
    }
  }
  return given;
}

/**
 * The computer of a server that the phone builds itself, for a host that cannot send its computer (an older Mac app):
 * the agents have no avatar, task, start time or dev servers.
 */
export function liveActivityLocalComputer(server: LiveActivitySummaryServer): LiveActivityComputer {
  const serverId = server.id ?? "";
  return {
    id: serverId,
    name: limit(server.name, SERVER_LIMIT),
    agents: server.agents.map((agent) => ({
      id: agent.id ?? "",
      name: limit(agent.name, LIVE_ACTIVITY_COMPUTER_LIMITS.agentName),
      avatar: "",
      task: "",
      startedAt: 0,
      subagents: agent.subagents,
    })),
    agentCount: server.agents.length,
    subagentCount: server.agents.reduce((sum, agent) => sum + agent.subagents, 0),
    servers: [],
    serverCount: 0,
  };
}

/**
 * The working agents of one runtime snapshot, as the host sees them: an agent with an active turn or running work that
 * waits for no answer, approval or browser step, or with running subagents (a subagent turn without a count is 1).
 */
export function liveActivitySummaryAgents(snapshot: AgentRuntimeSnapshot): LiveActivitySummaryAgent[] {
  const waiting = new Set(
    [...snapshot.pendingApprovals, ...snapshot.pendingBrowserTakeovers, ...snapshot.pendingPrompts].map(
      (request) => request.agentId,
    ),
  );
  const subagents = new Map<string, number>();
  for (const turn of snapshot.subagentTurns ?? []) subagents.set(turn.agentId, turn.running ?? 1);
  const turns = new Set([
    ...snapshot.activeTurns.map((turn) => turn.agentId),
    ...snapshot.work.filter((work) => work.status !== "failed").map((work) => work.agentId),
  ]);
  return snapshot.agents.flatMap((agent) => {
    const count = subagents.get(agent.id) ?? 0;
    return (turns.has(agent.id) && !waiting.has(agent.id)) || count > 0
      ? [{ id: agent.id, name: agent.name, subagents: count }]
      : [];
  });
}

function limit(value: string, length: number): string {
  const characters = Array.from(value.replace(/\s+/gu, " ").trim());
  return characters.length > length ? `${characters.slice(0, length - 1).join("")}…` : characters.join("");
}
