import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import type { AgentDockFiles } from "@codebot/ui/features/agent-dock/AgentDock";
import { currentText } from "@codebot/ui/text";
import { insertFileReferences, insertPastedText, pastedFileReferences } from "../conversation/composer-draft";
import { importPastedFiles, pastePreviewTracker } from "../conversation/stores/composer-actions";

const { t, errorMessage } = currentText();

/**
 * Pasted and dropped files of the dock chat. It uses the code of the main chat (`importPastedFiles`: limits, upload,
 * errors) and the same app calls, so a picture in the dock is a draft attachment like one in the main chat.
 */
export function createAgentDockFiles(
  serverId: () => string,
  agent: {
    importAttachmentData: Window["codebot"]["agent"]["importAttachmentData"];
    discardDraftAttachment: Window["codebot"]["agent"]["discardDraftAttachment"];
  },
): AgentDockFiles {
  const discard: AgentDockFiles["discard"] = (attachments) => {
    for (const attachment of attachments) void agent.discardDraftAttachment(attachment.id, serverId()).catch(() => {});
  };
  return {
    discard,
    async paste({ files, text, attached, selection, pastedText, key, setPreviews }) {
      const before = text();
      const fallback = () => {
        if (pastedText === undefined) return undefined;
        return insertPastedText(text(), pastedText, { before, selection });
      };
      const previews = pastePreviewTracker(key, setPreviews);
      const server = serverId();
      try {
        const imported = await importPastedFiles(
          files,
          () => attached().length,
          (data) => agent.importAttachmentData(data, server),
          previews.onAccepted,
        );
        const room = Math.max(0, INPUT_LIMITS.attachments - attached().length);
        const accepted = imported.slice(0, room);
        discard(imported.slice(room));
        const limit = imported.length > accepted.length;
        if (!accepted.length) {
          return {
            result: fallback(),
            accepted: [],
            error: limit ? t("composer.error.attachmentLimit", { limit: INPUT_LIMITS.attachments }) : undefined,
          };
        }
        // A picture shows once, as its thumbnail: it gets no chip in the text. Another file keeps its chip.
        const named = accepted.filter((file) => file.kind !== "image");
        const result = named.length
          ? insertFileReferences(text(), pastedFileReferences(named), { before, selection })
          : undefined;
        if (result && result.value.length > INPUT_LIMITS.messageText) {
          discard(accepted);
          return { result: undefined, accepted: [], error: t("error.agent.messageTooLong") };
        }
        return {
          result,
          accepted,
          error: limit ? t("composer.error.attachmentLimit", { limit: INPUT_LIMITS.attachments }) : undefined,
        };
      } catch (error) {
        return {
          result: fallback(),
          accepted: [],
          error: errorMessage(error, t("composer.error.keepAttachments")),
        };
      } finally {
        previews.stop();
      }
    },
  };
}
