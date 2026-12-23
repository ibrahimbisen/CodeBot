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
