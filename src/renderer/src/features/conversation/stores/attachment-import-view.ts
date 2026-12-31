import type { AttachmentImportEvent, DraftAttachment } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { actionToast } from "../../../action-toast";
import { createAttachmentImportSounds } from "../attachment-import-sounds";
import { composerDraftKey } from "../conversation-keys";
import type { ConversationRuntime } from "../conversation-runtime";
import type { ConversationTarget } from "../conversation-types";
import type { createAttachmentUploadStore } from "./attachment-upload-store";
import type { createThreadComposerActions } from "./thread-composer-actions";

interface AttachmentImportViewDeps {
  agent: Pick<
    ConversationRuntime["agent"],
    "onAttachmentImport" | "discardAttachmentImport" | "discardDraftAttachment"
  >;
  resources: {
    importTargetAgents: Map<string, ConversationTarget>;
    importOwners: Map<string, object>;
  };
  uploads: ReturnType<typeof createAttachmentUploadStore>;
  thread: Pick<
    ReturnType<typeof createThreadComposerActions>,
    "openDraftKey" | "claimImport" | "releaseImport" | "addFiles"
  >;
  currentTarget: () => ConversationTarget | undefined;
  clearConversationError: (target: ConversationTarget) => void;
  setConversationErrors: (update: (current: Record<string, string>) => Record<string, string>) => void;
  setComposerError: (error: string | null) => void;
  syncAttachmentImports: () => void;
  addAttachments: (attachments: DraftAttachment[], target: ConversationTarget) => Promise<unknown>;
}

type ImportEvent<Type extends AttachmentImportEvent["type"]> = Extract<AttachmentImportEvent, { type: Type }>;

const ENDED = {};

export function openAttachmentImportView(deps: AttachmentImportViewDeps): () => void {
  const { agent, resources, uploads, thread } = deps;
  const sounds = createAttachmentImportSounds();
  const view = {};
  let closed = false;

  function started(event: ImportEvent<"started">): void {
    const retried = uploads.get(event.requestId);
    if (!retried && thread.openDraftKey() !== undefined) {
      if (!thread.claimImport(event.requestId, event.serverId)) return;
      resources.importOwners.set(event.requestId, view);
      sounds.started(event.requestId);
      return;
    }
    const target = retried?.target ?? deps.currentTarget();
    if (target?.serverId === event.serverId) {
      resources.importTargetAgents.set(event.requestId, target);
      resources.importOwners.set(event.requestId, view);
      deps.clearConversationError(target);
      sounds.started(event.requestId);
      if (event.files.length > 0) uploads.start(event.requestId, target, event.files);
    }
    deps.syncAttachmentImports();
    deps.setComposerError(null);
  }

  function endedInThread(event: ImportEvent<"completed" | "error">, key: string): void {
    if (event.type === "error") {
      sounds.cancel(event.requestId);
      agent.discardAttachmentImport?.(event.requestId);
      const { t, errorMessage } = currentText();
      actionToast.error(errorMessage(event.message, t("composer.upload.failed")));
      return;
    }
    if (event.attachments.length > 0) sounds.finished(event.requestId, "success");
    else sounds.cancel(event.requestId);
    thread.addFiles(key, event.serverId, event.attachments);
  }

  function failed(event: ImportEvent<"error">): void {
    const target = resources.importTargetAgents.get(event.requestId);
    resources.importTargetAgents.delete(event.requestId);
    deps.syncAttachmentImports();
    if (target) {
      sounds.finished(event.requestId, "error");
      const { t, errorMessage } = currentText();
      const message = errorMessage(event.message, t("composer.upload.failed"));
      if (uploads.get(event.requestId)) uploads.fail(event.requestId, message);
      else deps.setConversationErrors((current) => ({ ...current, [composerDraftKey(target)]: message }));
    } else sounds.cancel(event.requestId);
    if (!uploads.get(event.requestId)) agent.discardAttachmentImport?.(event.requestId);
  }

  function completed(event: ImportEvent<"completed">): void {
    const target = resources.importTargetAgents.get(event.requestId);
    if (!target) {
      sounds.cancel(event.requestId);
      deps.syncAttachmentImports();
      for (const attachment of event.attachments) void agent.discardDraftAttachment(attachment.id, event.serverId);
      return;
    }
    if (event.attachments.length > 0) sounds.finished(event.requestId, "success");
    else sounds.cancel(event.requestId);
    void deps.addAttachments(event.attachments, target).finally(() => {
      resources.importTargetAgents.delete(event.requestId);
      uploads.remove(event.requestId);
      deps.syncAttachmentImports();
    });
  }

  function ended(event: ImportEvent<"completed" | "error">): void {
    const owner = resources.importOwners.get(event.requestId);
    if (owner ? owner !== view : closed) return;
    resources.importOwners.set(event.requestId, ENDED);
    const threadKey = thread.releaseImport(event.requestId);
    if (threadKey !== undefined) endedInThread(event, threadKey);
    else if (event.type === "error") failed(event);
    else completed(event);
  }

  function stopWhenDone(): void {
    if (!closed || Array.from(resources.importOwners.values()).includes(view)) return;
    unsubscribe();
    sounds.dispose();
  }

  const unsubscribe = agent.onAttachmentImport((event) => {
    if (event.type === "progress") uploads.progress(event.requestId, event.sent);
    else if (event.type !== "started") ended(event);
    else if (!closed) started(event);
    stopWhenDone();
  });

  return () => {
    closed = true;
    stopWhenDone();
  };
}
