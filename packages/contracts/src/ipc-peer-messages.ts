import { isDynamicRecord } from "./runtime-values";

export type PeerMessagesSettings = {
  enabled: boolean;
  available: boolean;
};

export function decodePeerMessagesSettings(value: unknown): PeerMessagesSettings {
  if (!isDynamicRecord(value) || typeof value.enabled !== "boolean" || typeof value.available !== "boolean") {
    throw new Error("Invalid settings of the other servers.");
  }
  return { enabled: value.enabled, available: value.available };
}

export type PeerAgent = {
  id: string;
  name: string;
  title: string;
  description: string;
  server: string;
  online: boolean;
};

function isPeerAgent(value: unknown): value is PeerAgent {
  if (!isDynamicRecord(value) || typeof value.online !== "boolean") return false;
  return ["id", "name", "title", "description", "server"].every((key) => typeof value[key] === "string");
}

export function decodePeerAgents(value: unknown): { agents: PeerAgent[] } {
  if (!isDynamicRecord(value) || !Array.isArray(value.agents) || !value.agents.every(isPeerAgent)) {
    throw new Error("Invalid agents of the other servers.");
  }
  return { agents: value.agents };
}
