import { Button, Lock, MessageCircle, MessageCirclePlus } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { For, Show } from "solid-js";
import type { AgentProjectScope } from "./project-scope";

export function ClosedMainChat(props: {
  agentName: string;
  scope: AgentProjectScope;
  chats?: readonly { id: string; title: string }[] | undefined;
  onOpenChat?: ((taskId: string) => void) | undefined;
  onNewChat: (() => void) | undefined;
}) {
  const { t } = useText();
  const owner = () => props.scope.ownerName ?? t("project.sharing.ownerHost");
  const noChat = () => props.scope.chatCount === 0;
  const canStart = () => props.scope.level !== "view" && props.onNewChat !== undefined;
  const body = () => {
    if (noChat())
      return t(canStart() ? "project.sharing.empty.chat" : "project.sharing.empty.view", { owner: owner() });
    return t(canStart() ? "project.sharing.closedMain.chat" : "project.sharing.closedMain.view", { owner: owner() });
  };
  return (
    <section class="project-closed-main" aria-labelledby="project-closed-main-title" data-empty={noChat()}>
      <Lock class="project-closed-main-icon" aria-hidden="true" />
      <h2 id="project-closed-main-title" class="project-closed-main-title">
        {t("project.sharing.closedMain.title", { agent: props.agentName })}
      </h2>
      <p class="project-closed-main-body">{body()}</p>
      <Show when={props.onOpenChat !== undefined && (props.chats?.length ?? 0) > 0}>
        <ul class="project-closed-main-chats" aria-label={t("project.sharing.closedMain.row")}>
          <For each={props.chats}>
            {(chat) => (
              <li>
                <Button type="button" variant="ghost" onClick={() => props.onOpenChat?.(chat.id)}>
                  <MessageCircle aria-hidden="true" />
                  <span class="project-closed-main-chat">{chat.title}</span>
                </Button>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={canStart() ? props.onNewChat : undefined}>
        {(start) => (
          <Button type="button" variant="secondary" onClick={() => start()()}>
            <MessageCirclePlus aria-hidden="true" />
            {t("project.sharing.newChat")}
          </Button>
        )}
      </Show>
    </section>
  );
}

export function EndedChat(props: { owner: string | null; project: string; onClose: () => void }) {
  const { t } = useText();
  return (
    <section class="project-closed-main" role="status" aria-labelledby="project-ended-title" data-ended="true">
      <Lock class="project-closed-main-icon" aria-hidden="true" />
      <h2 id="project-ended-title" class="project-closed-main-title">
        {t("project.sharing.ended.title")}
      </h2>
      <p class="project-closed-main-body">
        {t("project.sharing.ended.body", {
          owner: props.owner ?? t("project.sharing.ownerHost"),
          project: props.project,
        })}
      </p>
      <Button type="button" variant="secondary" onClick={props.onClose}>
        {t("project.sharing.ended.close")}
      </Button>
    </section>
  );
}

export function ViewOnlyNote(props: { owner: string | null }) {
  const { t } = useText();
  return (
    <p class="channel-preview-notice project-view-only-note" role="note">
      {t("project.sharing.viewOnly.note", { owner: props.owner ?? t("project.sharing.ownerHost") })}
    </p>
  );
}

export function WithheldThreadLink(props: { onOpen: () => void }) {
  const { t } = useText();
  return (
    <Button type="button" variant="ghost" size="sm" class="project-withheld-link" onClick={props.onOpen}>
      {t("project.sharing.report.openThread")}
    </Button>
  );
}
