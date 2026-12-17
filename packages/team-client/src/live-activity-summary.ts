import type { AgentRuntimeSnapshot } from "@codebot/contracts/ipc";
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
  options: { t: MobileTranslate; scope: LiveActivitySummaryScope; idle: "idle" | "end" },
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
  if (agentCount === 0) {
    if (options.idle === "end") return null;
    return {
      ...base,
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
