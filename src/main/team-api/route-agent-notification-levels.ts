import { parseSetAgentNotificationLevelInput, parseSetOwnServerNotificationLevelInput } from "@codebot/contracts/ipc";
import {
  AGENT_NOTIFICATION_LEVELS_CAPABILITY,
  AGENT_NOTIFICATION_LEVELS_ROUTES,
} from "@codebot/contracts/team-protocol/agent-notification-levels-v1";
import { sourceText } from "@codebot/i18n/source";
import { runCauseEffect } from "../../backend/effect-boundary";
import type { TeamApiAgentNotificationLevels, TeamApiAgents } from "./dependencies";
import { HttpError } from "./http-error";
import type { RouteOutcome, TeamApiRequestContext } from "./request-context";
import { readJson, requireVisibleBodyAgent } from "./request-helpers";

export async function routeAgentNotificationLevels(
  context: TeamApiRequestContext,
  levels: TeamApiAgentNotificationLevels | undefined,
  agents: Pick<TeamApiAgents, "listAgents">,
  hiddenAgentIds: ReadonlySet<string>,
): Promise<RouteOutcome> {
  const { method, url, capabilities, request, json, member } = context;
  if (method !== "POST" || !Object.values(AGENT_NOTIFICATION_LEVELS_ROUTES).some((path) => path === url.pathname))
    return "unmatched";
  if (!levels || !capabilities.has(AGENT_NOTIFICATION_LEVELS_CAPABILITY))
    throw new HttpError(400, sourceText("error.team.agentNotificationLevelsUnsupported"));
  const body = await readJson(request);
  if (url.pathname === AGENT_NOTIFICATION_LEVELS_ROUTES.read)
    return json(200, levels.snapshot(member.id, hiddenAgentIds));
  if (url.pathname === AGENT_NOTIFICATION_LEVELS_ROUTES.server) {
    await runCauseEffect(levels.setServer(member.id, parseSetOwnServerNotificationLevelInput(body).level));
    return json(200, levels.snapshot(member.id, hiddenAgentIds));
  }
  requireVisibleBodyAgent(body, hiddenAgentIds);
  // A joined server keeps no end time: the client times a mute of a joined server itself.
  if (typeof body === "object" && body !== null && "until" in body)
    throw new HttpError(400, "Invalid agent notification level request.");
  const input = parseSetAgentNotificationLevelInput(body);
  if (!agents.listAgents().some((agent) => agent.id === input.agentId))
    throw new HttpError(404, sourceText("error.team.agentNotFound"));
  await runCauseEffect(levels.set(member.id, input));
  return json(200, levels.snapshot(member.id, hiddenAgentIds));
}
