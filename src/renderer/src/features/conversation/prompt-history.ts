import { rewriteAttachmentReferences } from "@codebot/contracts/attachment-references";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { createSignal } from "solid-js";

// Prompt history (ArrowUp/ArrowDown in the composer) and prompt stash (Mod+S in the composer).
// Both keep text only: attachment references become their file names. Both stay in this client's localStorage.

const HISTORY_STORAGE_KEY = "codebot:prompt-history:v1";
const STASH_STORAGE_KEY = "codebot:prompt-stash:v1";
export const PROMPT_HISTORY_LIMIT = 100;
export const PROMPT_STASH_LIMIT = 20;

export interface PromptHistoryEntry {
  scope: string;
  text: string;
}

type PromptStorage = Pick<Storage, "getItem" | "setItem">;

function storage(): PromptStorage | undefined {
  try {
    return window.localStorage;
  } catch {
    return undefined;
  }
}

function readJsonArray(key: string): unknown[] {
  try {
    const parsed = JSON.parse(storage()?.getItem(key) ?? "[]");
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function writeJson(key: string, value: unknown): void {
  try {
    storage()?.setItem(key, JSON.stringify(value));
  } catch {}
}

export function promptPlainText(text: string): string {
  return rewriteAttachmentReferences(text, () => null).trim();
}

function readHistory(): PromptHistoryEntry[] {
  return readJsonArray(HISTORY_STORAGE_KEY).flatMap((item) => {
    if (!isDynamicRecord(item)) return [];
    const { scope, text } = item;
    return typeof scope === "string" && typeof text === "string" && text ? [{ scope, text }] : [];
  });
}

function readStash(): string[] {
  return readJsonArray(STASH_STORAGE_KEY).flatMap((item) => (typeof item === "string" && item ? [item] : []));
}

// Oldest first. Shared by all composers of this window.
const [history, setHistory] = createSignal<PromptHistoryEntry[]>(readHistory());
const [stash, setStash] = createSignal<string[]>(readStash());

export function recordPrompt(scope: string, text: string): void {
  const plain = promptPlainText(text);
  if (!plain) return;
  // A prompt sent again moves to the end. Keep the newest PROMPT_HISTORY_LIMIT prompts of each chat.
  const kept = history().filter((entry) => !(entry.scope === scope && entry.text === plain));
  kept.push({ scope, text: plain });
  const perScope = new Map<string, number>();
  const next: PromptHistoryEntry[] = [];
  for (let index = kept.length - 1; index >= 0; index -= 1) {
    const entry = kept[index];
    if (!entry) continue;
    const count = perScope.get(entry.scope) ?? 0;
    if (count >= PROMPT_HISTORY_LIMIT || next.length >= PROMPT_HISTORY_LIMIT * 5) continue;
    perScope.set(entry.scope, count + 1);
    next.push(entry);
  }
  next.reverse();
  setHistory(next);
  writeJson(HISTORY_STORAGE_KEY, next);
}

// Newest first: the prompts of this chat, then the recent prompts of the other chats.
export function promptHistoryFor(scope: string): string[] {
  const entries = history();
  const own: string[] = [];
  const others: string[] = [];
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const entry = entries[index];
    if (!entry) continue;
    (entry.scope === scope ? own : others).push(entry.text);
  }
  const seen = new Set(own);
  const fallback: string[] = [];
  for (const text of others) {
    if (fallback.length >= PROMPT_HISTORY_LIMIT) break;
    if (seen.has(text)) continue;
    seen.add(text);
    fallback.push(text);
  }
  return [...own, ...fallback];
}

// Browse state of one composer. `navigate` returns the text to show, or undefined to keep the native key action.
export function createPromptHistoryBrowser(scope: () => string) {
  let browsing: { scope: string; index: number; draft: string; shown: string } | null = null;
  return {
    navigate(direction: "previous" | "next", value: string, caretAtStart: boolean): string | undefined {
      const key = scope();
      if (browsing && (browsing.scope !== key || browsing.shown !== value)) browsing = null;
      const entries = promptHistoryFor(key);
      if (direction === "previous") {
        if (!browsing && value !== "" && !caretAtStart) return undefined;
        const index = browsing ? browsing.index + 1 : 0;
        const text = entries[index];
        if (text === undefined) return undefined;
        browsing = { scope: key, index, draft: browsing?.draft ?? value, shown: text };
        return text;
      }
      if (!browsing) return undefined;
      const index = browsing.index - 1;
      if (index < 0) {
        const draft = browsing.draft;
        browsing = null;
        return draft;
      }
      const text = entries[index] ?? browsing.draft;
      browsing = { ...browsing, index, shown: text };
      return text;
    },
    reset() {
      browsing = null;
    },
  };
}

export const promptStash = stash;

export function pushPromptStash(text: string): boolean {
  const plain = promptPlainText(text);
  if (!plain) return false;
  const next = [...stash(), plain].slice(-PROMPT_STASH_LIMIT);
  setStash(next);
  writeJson(STASH_STORAGE_KEY, next);
  return true;
}

export function popPromptStash(): string | undefined {
  const current = stash();
  const text = current.at(-1);
  if (text === undefined) return undefined;
  const next = current.slice(0, -1);
  setStash(next);
  writeJson(STASH_STORAGE_KEY, next);
  return text;
}
