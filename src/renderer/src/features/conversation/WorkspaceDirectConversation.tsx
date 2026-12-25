import type { TeamPresenceMember } from "@codebot/contracts/ipc";
import { unloadedHistory } from "@codebot/ui/features/conversation/ChatScrollRail";
import type { DirectDraft } from "@codebot/ui/features/conversation/DirectConversation";
import { useText } from "@codebot/ui/text";
import { Loading, untrack } from "solid-js";
import { DirectConversation } from "../../lazy-views";
import { usePlatform } from "../../platform";
import { deviceSendShortcut } from "../../send-shortcut-preference";
import { useServerScope } from "../servers/server-scope";
import { useServers } from "../servers/servers-context";
import { usePresence } from "../team/team-context";
import { useConversationController } from "./conversation-controller-context";
import { useDirectMessages } from "./direct-messages-context";

export function WorkspaceDirectConversation(props: { member: TeamPresenceMember }) {
  const platform = usePlatform();
  const scope = useServerScope();
  const { activeServerSupportsCapability, activeServerId } = useServers();
  const { currentTeamMember } = usePresence();
  const {
    directConversations,
    directConversationLoading,
    directConversationError,
    directConversationPages,
    directOlderLoading,
    directOlderErrors,
    directTypingMemberIds,
    sendDirectMessage,
    markDirectMessagesRead,
    loadOlderDirectMessages,
    openDirectMessage,
    setDirectTyping,
  } = useDirectMessages();
  const { t } = useText();
  const { directDrafts, setDirectDrafts, directSending, setDirectSending } = useConversationController();
  // This view is made again for each person, so the key is read once: a send that ends later writes to its own chat.
  const draftKey = untrack(() => `${activeServerId()}\0${currentTeamMember()?.id ?? ""}\0${props.member.id}`);
  const draft: DirectDraft = {
    text: () => directDrafts()[draftKey] ?? "",
    setText: (text) => setDirectDrafts((current) => ({ ...current, [draftKey]: text })),
    sending: () => directSending().has(draftKey),
    setSending: (sending) =>
      setDirectSending((current) => {
        const next = new Set(current);
        if (sending) next.add(draftKey);
        else next.delete(draftKey);
        return next;
      }),
  };

  return (
    <Loading
      fallback={
        <main class="direct-conversation" aria-label={t("conversation.direct.loadingLabel")}>
          <div class="direct-conversation-state" role="status">
            {t("conversation.direct.loading")}
          </div>
        </main>
      }
    >
      <DirectConversation
        draft={draft}
        connectionReady={scope.loaded()}
        member={props.member}
        currentMemberId={currentTeamMember()?.id ?? ""}
        snapshot={directConversations()[props.member.id]}
        loading={directConversationLoading()}
        loadError={directConversationError()}
        hasOlder={
          activeServerSupportsCapability("conversation-pagination") &&
          (directConversationPages()[props.member.id]?.hasOlder ?? false)
        }
        unloadedHistory={unloadedHistory(directConversationPages()[props.member.id])}
        loadingOlder={directOlderLoading()[props.member.id] === true}
        olderError={directOlderErrors()[props.member.id] ?? null}
        typing={directTypingMemberIds().has(props.member.id)}
        onSend={sendDirectMessage}
        onMarkRead={() => markDirectMessagesRead(props.member.id)}
        onLoadOlder={() => void loadOlderDirectMessages(props.member.id)}
        onOpenMessage={(messageId) => openDirectMessage(props.member.id, messageId)}
        onTypingChange={setDirectTyping}
        sendShortcut={deviceSendShortcut(platform.appInfo()?.platform)}
      />
    </Loading>
  );
}
