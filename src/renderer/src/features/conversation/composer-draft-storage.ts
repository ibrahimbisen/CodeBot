import { rewriteAttachmentReferences } from "@codebot/contracts/attachment-references";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { createEffect, onCleanup } from "solid-js";
import { EMPTY_DRAFT } from "./composer-draft";
import { composerDraftKey } from "./conversation-keys";
import type { ComposerDraft } from "./conversation-types";

const COMPOSER_DRAFTS_STORAGE_KEY = "codebot:composer-drafts";
const WRITE_DELAY_MS = 300;

type Drafts = Record<string, ComposerDraft>;

export interface StoredComposerDrafts {
  agents: Drafts;
  channels: Drafts;
  threads: Drafts;
  /** The text of a direct chat with a person. Direct chats send text only. */
  direct?: Record<string, string>;
}

interface ComposerDraftOwner {
  drafts: () => Drafts;
  channelDrafts: () => Drafts;
  threadDrafts: () => Drafts;
  editingAgentId: () => string | null;
  editingServerId: () => string | null;
  editingDraftBackup: () => ComposerDraft | null;
  threadQueueEdit: () => { draftKey: string; backup: ComposerDraft } | null;
  unsentTexts: () => Record<string, string[]>;
  unsentChannelTexts?: () => Record<string, string[]>;
  directDrafts?: () => Record<string, string>;
}

function withUnsent(drafts: Drafts, unsent: Record<string, string[]>): Drafts {
  const merged = { ...drafts };
  for (const [key, texts] of Object.entries(unsent)) {
    const draft = merged[key] ?? EMPTY_DRAFT;
    merged[key] = { ...draft, text: [...texts, draft.text].filter((text) => text.trim()).join("\n\n") };
  }
  return merged;
}

export function readStoredComposerDrafts(): StoredComposerDrafts {
  try {
    return decodeStoredDrafts(JSON.parse(window.localStorage.getItem(COMPOSER_DRAFTS_STORAGE_KEY) ?? "null"));
  } catch {
    return { agents: {}, channels: {}, threads: {} };
  }
}

function decodeStoredDrafts(value: unknown): StoredComposerDrafts {
  return isDynamicRecord(value)
    ? {
        agents: decodeDrafts(value.agents),
        channels: decodeDrafts(value.channels),
        threads: decodeThreadDrafts(value.threads),
        direct: decodeDirectDrafts(value.direct),
      }
    : { agents: {}, channels: {}, threads: {} };
}

export function writeComposerDraftsOnChange(owner: ComposerDraftOwner): void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const write = () => {
    clearTimeout(timer);
    timer = undefined;
    const agents = { ...owner.drafts() };
    const editAgentId = owner.editingAgentId();
    const editServerId = owner.editingServerId();
    if (editAgentId && editServerId)
      agents[composerDraftKey({ agentId: editAgentId, serverId: editServerId })] =
        owner.editingDraftBackup() ?? EMPTY_DRAFT;
    const threads = { ...owner.threadDrafts() };
    const threadEdit = owner.threadQueueEdit();
    if (threadEdit) threads[threadEdit.draftKey] = threadEdit.backup;
    try {
      window.localStorage.setItem(
        COMPOSER_DRAFTS_STORAGE_KEY,
        JSON.stringify({
          agents: storableDrafts(withUnsent(agents, owner.unsentTexts())),
          channels: storableDrafts(withUnsent(owner.channelDrafts(), owner.unsentChannelTexts?.() ?? {})),
          threads: storableThreadDrafts(threads),
          direct: storableDirectDrafts(owner.directDrafts?.() ?? {}),
        }),
      );
    } catch {}
  };
  createEffect(
    () =>
      [
        owner.drafts(),
        owner.channelDrafts(),
        owner.threadDrafts(),
        owner.editingAgentId(),
        owner.editingDraftBackup(),
        owner.threadQueueEdit(),
        owner.unsentTexts(),
        owner.unsentChannelTexts?.(),
        owner.directDrafts?.(),
      ] as const,
    () => {
      timer ??= setTimeout(write, WRITE_DELAY_MS);
    },
    { defer: true },
  );
  const flush = () => {
    if (timer !== undefined) write();
  };
  window.addEventListener("pagehide", flush);
  onCleanup(() => {
    window.removeEventListener("pagehide", flush);
    flush();
  });
}

function storableDrafts(drafts: Drafts): Record<string, { text: string }> {
  return Object.fromEntries(
    Object.entries(drafts).flatMap(([key, draft]) => {
      const text = rewriteAttachmentReferences(draft.text, () => null);
      return text.trim() ? [[key, { text }]] : [];
    }),
  );
}

function storableThreadDrafts(drafts: Drafts): Record<string, string> {
  return Object.fromEntries(Object.entries(storableDrafts(drafts)).map(([key, draft]) => [key, draft.text]));
}

function storableDirectDrafts(drafts: Record<string, string>): Record<string, string> {
  return Object.fromEntries(Object.entries(drafts).filter(([, text]) => text.trim()));
}

function decodeDirectDrafts(value: unknown): Record<string, string> {
  if (!isDynamicRecord(value)) return {};
  return Object.fromEntries(Object.entries(value).flatMap(([key, text]) => (isString(text) ? [[key, text]] : [])));
}

function decodeDrafts(value: unknown): Drafts {
  if (!isDynamicRecord(value)) return {};
  return Object.fromEntries(
    Object.entries(value).flatMap(([key, draft]) =>
      isDynamicRecord(draft) && isString(draft.text)
        ? [[key, { text: draft.text, attachments: [], replyToMessageId: null }]]
        : [],
    ),
  );
}

function decodeThreadDrafts(value: unknown): Drafts {
  if (!isDynamicRecord(value)) return {};
  return Object.fromEntries(
    Object.entries(value).flatMap(([key, text]) =>
      isString(text) ? [[key, { text, attachments: [], replyToMessageId: null }]] : [],
    ),
  );
}
