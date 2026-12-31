import { isDynamicRecord, isOneOf } from "./runtime-values";

export const AGENT_THREAD_OPENINGS = ["when-asked", "when-helpful"] as const;
export type AgentThreadOpening = (typeof AGENT_THREAD_OPENINGS)[number];

export interface AgentThreadOpeningSettings {
  opening: AgentThreadOpening;
}

export function isAgentThreadOpeningSettings(value: unknown): value is AgentThreadOpeningSettings {
  return isDynamicRecord(value) && isOneOf(AGENT_THREAD_OPENINGS, value.opening);
}
