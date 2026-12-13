import { createSignal } from "solid-js";

const STORAGE_KEY = "codebot.planModeChats.v1";
const LIMIT = 500;

function storedKeys(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((key): key is string => typeof key === "string") : [];
}

function readStored(): ReadonlySet<string> {
  try {
    return new Set(storedKeys(JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "[]")));
  } catch {
    return new Set();
  }
}

const [planChats, setPlanChats] = createSignal<ReadonlySet<string>>(readStored());

function chatKey(serverId: string, agentId: string): string {
  return `${serverId}:${agentId}`;
}

export function planModeOn(serverId: string, agentId: string): boolean {
  return planChats().has(chatKey(serverId, agentId));
}

export function setPlanMode(serverId: string, agentId: string, on: boolean): void {
  const next = new Set(planChats());
  if (on) next.add(chatKey(serverId, agentId));
  else next.delete(chatKey(serverId, agentId));
  const kept = [...next].slice(-LIMIT);
  setPlanChats(new Set(kept));
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(kept));
  } catch {
    return;
  }
}
