import { For, Show } from "solid-js";
import { useText } from "../../text";
import { SidebarGuestChatRow } from "./SidebarGuestChatRow";
import { useSidebarScope } from "./sidebar-scope";

export function SidebarGuestChatGroup() {
  const { props } = useSidebarScope();
  const { t } = useText();
  return (
    <Show when={(props.guestChats?.length ?? 0) > 0}>
      <section class="sidebar-chat-group sidebar-waiting-group" aria-label={t("guest-chat.list.title")}>
        <header>
          <h2 class="sidebar-waiting-group-name">{t("guest-chat.list.title")}</h2>
        </header>
        <For each={props.guestChats}>
          {(chat) => (
            <SidebarGuestChatRow
              chat={chat}
              active={false}
              onSelect={(serverId) => props.onSelectGuestChat?.(serverId)}
              onSetMuted={props.guestChatActions?.onSetMuted}
              onLeave={props.guestChatActions?.onLeave}
            />
          )}
        </For>
      </section>
    </Show>
  );
}
