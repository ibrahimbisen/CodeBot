import type { ChannelSummary } from "@codebot/contracts/ipc";
import { Archive, Bell, BellOff, ContextMenu, MessagesSquare, Pin, PinOff, RotateCcw } from "@codebot/ui";
import { Show } from "solid-js";
import { useText } from "../../text";
import { DeleteIcon, EditIcon } from "./SidebarIcons";
import { SidebarMoveToSubmenu } from "./SidebarMoveToSubmenu";
import type { SidebarPinnedItem } from "./sidebar-pins";
import { useSidebarScope } from "./sidebar-scope";

export function SidebarChannelContextMenu(menuProps: { channel: ChannelSummary; pinned: boolean }) {
  const { openDelete, props } = useSidebarScope();
  const { t } = useText();
  const ref = (): SidebarPinnedItem => ({ kind: "channel", id: menuProps.channel.id });
  const muted = () => props.mutedAgentIds?.has(menuProps.channel.id) ?? false;
  return (
    <ContextMenu.Portal>
      <ContextMenu.Content class="agent-context-menu" aria-label={t("sidebar.channelMenu.label")}>
        <Show when={props.onCreateChannel}>
          <ContextMenu.Item onSelect={() => props.onCreateChannel?.()}>
            <MessagesSquare class="agent-context-icon size-4" aria-hidden="true" />
            <span>{props.peopleChats === false ? t("sidebar.new.channelPlain") : t("sidebar.new.channel")}</span>
          </ContextMenu.Item>
        </Show>
        <ContextMenu.Item
          data-cuelume-tap="toggle"
          onSelect={() => (menuProps.pinned ? props.onUnpin(ref()) : props.onPin(ref()))}
        >
          <Show when={menuProps.pinned} fallback={<Pin class="agent-context-icon size-4" aria-hidden="true" />}>
            <PinOff class="agent-context-icon size-4" aria-hidden="true" />
          </Show>
          <span>{menuProps.pinned ? t("sidebar.unpin") : t("sidebar.pin")}</span>
        </ContextMenu.Item>
        <Show when={(menuProps.channel.people?.length ?? 0) > 0 && props.onSetAgentMuted}>
          {(setMuted) => (
            <ContextMenu.Item data-cuelume-tap="toggle" onSelect={() => setMuted()(menuProps.channel.id, !muted())}>
              <Show when={muted()} fallback={<BellOff class="agent-context-icon size-4" aria-hidden="true" />}>
                <Bell class="agent-context-icon size-4" aria-hidden="true" />
              </Show>
              <span>{muted() ? t("sidebar.channelMenu.unmute") : t("sidebar.channelMenu.mute")}</span>
            </ContextMenu.Item>
          )}
        </Show>
        <SidebarMoveToSubmenu chatId={menuProps.channel.id} />
        <ContextMenu.Item onSelect={() => props.onEditChannel?.(menuProps.channel.id)}>
          <EditIcon />
          <span>{t("sidebar.channelMenu.edit")}</span>
        </ContextMenu.Item>
        <Show when={props.onArchiveChannel}>
          {(archive) => (
            <ContextMenu.Item onSelectAfterClose={() => archive()(menuProps.channel.id)}>
              <Archive class="agent-context-icon size-4" aria-hidden="true" />
              <span>{t("sidebar.channelMenu.archive")}</span>
            </ContextMenu.Item>
          )}
        </Show>
        <Show when={props.onDeleteChannel}>
          <ContextMenu.Separator />
          <ContextMenu.Item
            class="ui-action-menu-danger agent-context-danger"
            disabled={menuProps.channel.activeTasks > 0}
            onSelect={() => openDelete("channel", menuProps.channel.id)}
          >
            <DeleteIcon />
            <span>{t("sidebar.channelMenu.delete")}</span>
          </ContextMenu.Item>
        </Show>
      </ContextMenu.Content>
    </ContextMenu.Portal>
  );
}

export function SidebarDeletedChannelContextMenu(menuProps: { channel: ChannelSummary }) {
  const { props } = useSidebarScope();
  const { t } = useText();
  return (
    <ContextMenu.Portal>
      <ContextMenu.Content class="agent-context-menu" aria-label={t("sidebar.channelMenu.label")}>
        <ContextMenu.Item onSelectAfterClose={() => props.onRestoreChannel?.(menuProps.channel.id)}>
          <RotateCcw class="agent-context-icon size-4" aria-hidden="true" />
          <span>{t("sidebar.channelMenu.restore")}</span>
        </ContextMenu.Item>
      </ContextMenu.Content>
    </ContextMenu.Portal>
  );
}
