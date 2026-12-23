import type { ChannelMember, ServerSummary } from "@codebot/contracts/ipc";
import { BellOff, CloudOff, ContextMenu, Pin, PinOff } from "@codebot/ui";
import { Show } from "solid-js";
import type { ComposerAgent } from "../../data";
import { useText } from "../../text";
import type { ChannelFace } from "../channels/ChannelAvatar";
import type { PersonProfile } from "../channels/PersonAvatar";
import { ServerActionItems } from "../servers/ServerActionItems";
import { SidebarMoveToSubmenu } from "./SidebarMoveToSubmenu";
import type { SidebarPinnedItem } from "./sidebar-pins";
import { useSidebarScope } from "./sidebar-scope";

export interface SidebarGuestChat {
  server: ServerSummary;
  host: PersonProfile;
  logoId: string;
  people: readonly ChannelFace[];
  members: ChannelMember[];
  agents: readonly ComposerAgent[];
  profiles: readonly PersonProfile[];
  listed: boolean;
  offline: boolean;
}

export function SidebarGuestChatMarks(props: { chat: SidebarGuestChat }) {
  return (
    <>
      <Show when={props.chat.server.notificationsMuted}>
        <BellOff class="size-3.5" />
      </Show>
      <Show when={props.chat.offline}>
        <CloudOff class="size-3.5" />
      </Show>
    </>
  );
}

export function SidebarGuestChatContextMenu(menuProps: { chatId: string; chat: SidebarGuestChat; pinned: boolean }) {
  const { props } = useSidebarScope();
  const { t } = useText();
  const ref = (): SidebarPinnedItem => ({ kind: "channel", id: menuProps.chatId });
  return (
    <ContextMenu.Portal>
      <ContextMenu.Content class="agent-context-menu" aria-label={t("guest-chat.rail.actions")}>
        <ContextMenu.Item
          data-cuelume-tap="toggle"
          onSelect={() => (menuProps.pinned ? props.onUnpin(ref()) : props.onPin(ref()))}
        >
          <Show when={menuProps.pinned} fallback={<Pin class="agent-context-icon size-4" aria-hidden="true" />}>
            <PinOff class="agent-context-icon size-4" aria-hidden="true" />
          </Show>
          <span>{menuProps.pinned ? t("sidebar.unpin") : t("sidebar.pin")}</span>
        </ContextMenu.Item>
        <SidebarMoveToSubmenu chatId={menuProps.chatId} />
        <ServerActionItems
          menu={ContextMenu}
          guestChat
          server={menuProps.chat.server}
          trigger={() => null}
          onSetMuted={props.guestChatActions?.onSetMuted}
          onLeave={props.guestChatActions?.onLeave}
        />
      </ContextMenu.Content>
    </ContextMenu.Portal>
  );
}
