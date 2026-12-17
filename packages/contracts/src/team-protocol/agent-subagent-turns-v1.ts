import { INPUT_LIMITS } from "../input-limits";
import { isIdentifier } from "../ipc-bounded-values";
import { isDynamicRecord, isNumber } from "../runtime-values";
import type { TeamProtocolV8BaseJsonObject, TeamProtocolV8BaseJsonValue } from "./v8-base";

export const AGENT_SUBAGENT_TURNS_CAPABILITY = "agent-subagent-turns-v1";

const ENTRY_KEYS = ["botId", "turnId", "running", "since", "threads"] as const;
const THREAD_KEYS = ["threadId", "running"] as const;

function isJsonObject(value: TeamProtocolV8BaseJsonValue | undefined): value is TeamProtocolV8BaseJsonObject {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isCount(value: TeamProtocolV8BaseJsonValue | undefined): boolean {
  return isNumber(value) && Number.isSafeInteger(value) && value >= 0;
}

function isV1Threads(threads: TeamProtocolV8BaseJsonValue): boolean {
  return (
    Array.isArray(threads) &&
    threads.length <= INPUT_LIMITS.agents &&
    threads.every((thread) => isJsonObject(thread) && isIdentifier(thread.threadId) && isCount(thread.running))
  );
}

function picked(entry: TeamProtocolV8BaseJsonObject, keys: readonly string[]): TeamProtocolV8BaseJsonObject {
  const result: TeamProtocolV8BaseJsonObject = {};
  for (const key of keys) if (entry[key] !== undefined) result[key] = entry[key];
  return result;
}

function isV1Entry(entry: TeamProtocolV8BaseJsonValue): boolean {
  return (
    isJsonObject(entry) &&
    isIdentifier(entry.botId) &&
    isIdentifier(entry.turnId) &&
    (entry.running === undefined || isCount(entry.running)) &&
    (entry.since === undefined || (isNumber(entry.since) && Number.isFinite(entry.since))) &&
    (entry.threads === undefined || isV1Threads(entry.threads))
  );
}

function v1Entries(entries: unknown, sending: boolean): TeamProtocolV8BaseJsonValue {
  if (!Array.isArray(entries)) throw new Error("Invalid subagent turns.");
  const json: TeamProtocolV8BaseJsonValue[] = JSON.parse(JSON.stringify(entries));
  const projected = json.map((entry) => {
    if (!isJsonObject(entry)) return entry;
    const result = picked(entry, ENTRY_KEYS);
    if (Array.isArray(result.threads))
      result.threads = result.threads.map((thread) => (isJsonObject(thread) ? picked(thread, THREAD_KEYS) : thread));
    return result;
  });
  return sending ? projected.filter(isV1Entry) : projected;
}

export function withRuntimeSnapshotSubagentTurns(
  projected: TeamProtocolV8BaseJsonValue,
  source: unknown,
  sending = false,
): TeamProtocolV8BaseJsonValue {
  if (!isDynamicRecord(projected) || projected.type !== "runtime-snapshot" || !isDynamicRecord(source)) {
    return projected;
  }
  const snapshot = projected.snapshot;
  const fromSnapshot = source.snapshot;
  if (!isDynamicRecord(snapshot) || !isDynamicRecord(fromSnapshot) || fromSnapshot.subagentTurns === undefined) {
    return projected;
  }
  return {
    ...projected,
    snapshot: { ...snapshot, subagentTurns: v1Entries(fromSnapshot.subagentTurns, sending) },
  };
}
