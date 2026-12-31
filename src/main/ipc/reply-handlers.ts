import {
  type AgentThreadOpeningSettings,
  isAgentThreadOpeningSettings,
  REPLY_ROUTES,
  REPLY_RULE_CAPABILITY,
  type ReplyRuleSettings,
  TURN_STEP_DETAILS_CAPABILITY,
  type TurnStepDetails,
  type TurnStepDetailsInput,
  type WorkingStyleSettings,
} from "@codebot/contracts/ipc";
import {
  AGENT_THREAD_OPENING_CAPABILITY,
  AGENT_THREAD_OPENING_ROUTES,
} from "@codebot/contracts/team-protocol/agent-thread-opening-v1";
import { WORKING_STYLE_CAPABILITY, WORKING_STYLE_ROUTES } from "@codebot/contracts/team-protocol/working-style-v1";
import { sourceText } from "@codebot/i18n/source";
import type { AgentService } from "../../backend/agent-service";
import { runCauseEffect } from "../../backend/effect-boundary";
import type { ResponseDecoder } from "../../backend/protocol";
import type { RemoteServerManager } from "../remote-server-manager";
import {
  decodeReplyRuleFromHost,
  decodeThreadOpeningFromHost,
  decodeTurnStepDetailsFromHost,
  decodeWorkingStyleFromHost,
} from "../reply-decoding";
import { parseReplyRuleSettings, type ReplyRulePreferenceStore } from "../reply-rule-preference-store";
import { parseWorkingStyleSettings, type WorkingStylePreferenceStore } from "../working-style-preference-store";
import type { IpcGroupHandlers } from "./define-ipc-group";
import { scopedHandler, scopedQueryHandler } from "./scoped-handler";
import { isObject, requireString } from "./validation";

interface ReplyIpcDependencies {
  replyRule: Pick<ReplyRulePreferenceStore, "get" | "set">;
  workingStyle: Pick<WorkingStylePreferenceStore, "get" | "set">;
  service: Pick<AgentService, "readTurnStepDetails">;
  remoteServers: Pick<RemoteServerManager, "list" | "request">;
}

function parseTurnStepDetailsInput(value: unknown): TurnStepDetailsInput {
  if (!isObject(value)) throw new Error("A turn is required.");
  return { agentId: requireString(value.agentId, "agentId"), turnId: requireString(value.turnId, "turnId") };
}

function threadsWhenHelpful(): AgentThreadOpeningSettings {
  return { opening: "when-helpful" };
}

function parseThreadOpening(value: unknown): AgentThreadOpeningSettings {
  if (!isAgentThreadOpeningSettings(value)) throw new Error(sourceText("error.project.threadOpeningInvalid"));
  return value;
}

function threadOpeningUnsupported(): never {
  throw new Error(sourceText("error.project.threadOpeningUnsupported"));
}

export function replyIpcHandlers({
  replyRule,
  workingStyle,
  service,
  remoteServers,
}: ReplyIpcDependencies): Pick<IpcGroupHandlers, "replies"> {
  function remote<T>(
    serverId: string,
    capability: string,
    path: string,
    decoder: ResponseDecoder<T>,
    body:
      | Record<string, never>
      | ReplyRuleSettings
      | WorkingStyleSettings
      | AgentThreadOpeningSettings
      | TurnStepDetailsInput,
  ): Promise<T> {
    const host = remoteServers.list().find((server) => server.id === serverId);
    if (!host?.compatibility?.capabilities.includes(capability))
      throw new Error(`The server does not have ${capability}.`);
    return runCauseEffect(remoteServers.request(serverId, path, decoder, { method: "POST", body }));
  }
  return {
    replies: {
      getRule: scopedQueryHandler({
        local: () => replyRule.get(),
        remote: (serverId) => remote(serverId, REPLY_RULE_CAPABILITY, REPLY_ROUTES.rule, decodeReplyRuleFromHost, {}),
      }),
      setRule: scopedHandler(parseReplyRuleSettings, {
        local: (settings) => runCauseEffect(replyRule.set(settings)),
        remote: (settings, serverId) =>
          remote(serverId, REPLY_RULE_CAPABILITY, REPLY_ROUTES.updateRule, decodeReplyRuleFromHost, settings),
      }),
      getWorkingStyle: scopedQueryHandler({
        local: () => workingStyle.get(),
        remote: (serverId) =>
          remote(serverId, WORKING_STYLE_CAPABILITY, WORKING_STYLE_ROUTES.settings, decodeWorkingStyleFromHost, {}),
      }),
      setWorkingStyle: scopedHandler(parseWorkingStyleSettings, {
        local: (settings) => runCauseEffect(workingStyle.set(settings)),
        remote: (settings, serverId) =>
          remote(serverId, WORKING_STYLE_CAPABILITY, WORKING_STYLE_ROUTES.update, decodeWorkingStyleFromHost, settings),
      }),
      getThreadOpening: scopedQueryHandler({
        local: threadsWhenHelpful,
        remote: (serverId) =>
          remote(
            serverId,
            AGENT_THREAD_OPENING_CAPABILITY,
            AGENT_THREAD_OPENING_ROUTES.settings,
            decodeThreadOpeningFromHost,
            {},
          ),
      }),
      setThreadOpening: scopedHandler(parseThreadOpening, {
        local: threadOpeningUnsupported,
        remote: (settings, serverId) =>
          remote(
            serverId,
            AGENT_THREAD_OPENING_CAPABILITY,
            AGENT_THREAD_OPENING_ROUTES.update,
            decodeThreadOpeningFromHost,
            settings,
          ),
      }),
      readTurnSteps: scopedHandler(parseTurnStepDetailsInput, {
        local: ({ agentId, turnId }): TurnStepDetails => service.readTurnStepDetails(agentId, turnId),
        remote: (input, serverId) =>
          remote(
            serverId,
            TURN_STEP_DETAILS_CAPABILITY,
            REPLY_ROUTES.turnStepDetails,
            decodeTurnStepDetailsFromHost,
            input,
          ),
      }),
    },
  };
}
