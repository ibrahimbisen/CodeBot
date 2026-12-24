import { coordinatorText } from "@codebot/contracts/coordinator-text";
import type { ChannelSummary } from "@codebot/contracts/ipc";
import { Badge, BellOff, buttonVariants, ContextMenu } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, Show } from "solid-js";
import { useText } from "../../text";
import { ChannelAvatar } from "../channels/ChannelAvatar";
import { SidebarAgentIndicator, SidebarWaitChip, SidebarWaitTooltip } from "./SidebarAgentIndicator";
import { SidebarChannelContextMenu, SidebarDeletedChannelContextMenu } from "./SidebarChannelContextMenu";
import { SidebarGuestChatContextMenu, SidebarGuestChatMarks } from "./SidebarGuestChat";
import { SidebarNameTooltip } from "./SidebarNameTooltip";
import { sidebarUnreadBadge } from "./sidebar-agent-states";
import { sidebarChannelAttention, sidebarMessageLine, sidebarRelativeTime } from "./sidebar-attention";
import { SIDEBAR_WAIT_TITLE, sidebarAgentStateLabel, sidebarMessageTime } from "./sidebar-filtering";
import { useSidebarScope } from "./sidebar-scope";

export function SidebarChannelRow(rowProps: { channel: ChannelSummary; waiting?: boolean; top?: boolean }) {
  const {
    dragOffset,
    chatExpanded,
    draggedChatId,
    endChatDragging,
    now,
    chatDropPlacement,
    chatsDraggable,
    props,
    sidebarClickIsSuppressed,
    startChatDragging,
  } = useSidebarScope();
  const { t, format, sourceText } = useText();
  const active = () => props.activeChannelId === rowProps.channel.id;
  const channelWait = () => props.channelWaits?.[rowProps.channel.id];
  const muted = () => props.mutedAgentIds?.has(rowProps.channel.id) ?? false;
  const badgeState = createMemo(() => sidebarUnreadBadge(rowProps.channel.unreadCount, channelWait(), muted()));
  const wait = () => (rowProps.waiting ? channelWait() : undefined);
  const attention = () => sidebarChannelAttention(props, rowProps.channel);
  const expanded = () => !props.compact && chatExpanded(rowProps.channel.id);
  const listBadgeState = () => (!props.compact && attention() === "unread" ? undefined : badgeState());
  const waitLine = () => {
    const current = channelWait();
    if (!current) return "";
    const question = current.reason === "question" ? sidebarMessageLine(current.detail ?? "") : "";
    return question || t(SIDEBAR_WAIT_TITLE[current.reason]);
  };
  const stateLabel = () => {
    const current = channelWait();
    return current ? sidebarAgentStateLabel(current, t, format) : "";
  };
  const waitLabel = () => (stateLabel() ? `. ${stateLabel()}` : "");
  const draggable = () => !rowProps.channel.archived && chatsDraggable() && !props.compact && !rowProps.waiting;
  const [menuOpen, setMenuOpen] = createSignal(false);
  const title = () => rowProps.channel.title.trim();
  const guest = () => props.guestChats?.get(rowProps.channel.id);
  const hostName = () => guest()?.host.name?.trim() || t("guest-chat.hostFallback");
  const hostFirstName = () => guest()?.host.name?.trim().split(/\s+/)[0];
  const hostOffline = () => guest()?.offline === true;
  const shownName = () =>
    guest() ? t("guest-chat.row.label", { name: rowProps.channel.name, host: hostName() }) : rowProps.channel.name;
  const guestLabel = () => {
    const chat = guest();
    if (!chat) return "";
    const offline = hostOffline() ? `. ${t("guest-chat.row.offline", { host: hostName() })}` : "";
    return `${offline}${chat.server.notificationsMuted ? `. ${t("guest-chat.row.muted")}` : ""}`;
  };
  const mutedLabel = () => (muted() && !guest() ? `. ${t("sidebar.mute.sign")}` : "");
  const previewPending = () => props.channelPreviewsPending === true && !rowProps.channel.lastMessage;
  const time = () =>
    previewPending() || hostOffline() || guest()?.listed === false
      ? ""
      : attention() === "unread"
        ? sidebarRelativeTime(rowProps.channel.lastMessage?.at ?? rowProps.channel.createdAt, now(), t, format)
        : sidebarMessageTime(rowProps.channel.lastMessage?.at ?? rowProps.channel.createdAt, format);
  const lastMessageText = () => {
    if (hostOffline()) return t("guest-chat.row.offline", { host: hostName() });
    const message = rowProps.channel.lastMessage;
    if (!message) return guest() ? t("guest-chat.row.preview", { host: hostName() }) : undefined;
    return sidebarMessageLine(coordinatorText(message.author, message.text, sourceText));
  };
  const preview = () => {
    const text = waitLine() || (lastMessageText() ?? (previewPending() ? "" : t("sidebar.channel.noMessages")));
    return rowProps.channel.activeTasks > 0 ? t("sidebar.channel.workingPreview", { preview: text }) : text;
  };
  const labelPreview = () => (wait()?.detail && rowProps.channel.activeTasks === 0 ? "" : `. ${preview()}`);
  const unreadLabel = () =>
    rowProps.channel.unreadCount > 0 ? `. ${t("sidebar.channel.unread", { count: rowProps.channel.unreadCount })}` : "";
  const row = (): JSX.Element => (
    <ContextMenu.Root modal={false} onOpenChange={setMenuOpen}>
      <ContextMenu.Trigger
        as="button"
        type="button"
        class={[
          buttonVariants({ variant: "ghost" }),
          "agent-row channel-row",
          {
            "agent-row-active": active(),
            "sidebar-agent-row-dragging": draggedChatId() === rowProps.channel.id,
            "sidebar-guest-chat-offline": hostOffline(),
          },
        ]}
        aria-label={`${shownName()}${title() ? `, ${title()}` : ""}${hostOffline() ? "" : labelPreview()}${guestLabel()}${mutedLabel()}${waitLabel()}${unreadLabel()}`}
        aria-pressed={active() ? "true" : "false"}
        data-cuelume-navigate=""
        data-attention={attention()}
        data-expanded={expanded() ? "" : undefined}
        onClick={(event: MouseEvent) => {
          if (!sidebarClickIsSuppressed(event)) props.onSelectChannel?.(rowProps.channel.id);
        }}
      >
        <span class="agent-row-avatar">
          <ChannelAvatar
            members={guest()?.members ?? rowProps.channel.members}
            people={guest()?.people ?? rowProps.channel.people}
            profiles={guest()?.profiles ?? props.channelPeople}
            host={guest()?.host}
            agents={guest()?.agents ?? props.agents}
            layout="cluster"
            icon={rowProps.channel.icon}
            imageUrl={rowProps.channel.imageUrl}
            channelId={guest()?.logoId ?? rowProps.channel.id}
            name={rowProps.channel.name}
          />
          <SidebarAgentIndicator state={listBadgeState} />
        </span>
        <span class="agent-row-copy">
          <span class="agent-row-heading">
            <span class={["agent-row-title", { "sidebar-guest-chat-title": guest() !== undefined }]}>
              <strong dir="auto" title={rowProps.channel.name}>
                {rowProps.channel.name}
              </strong>
              <Show when={hostFirstName()}>
                <span class="sidebar-guest-chat-host" dir="auto" title={hostName()}>
                  · {hostFirstName()}
                </span>
              </Show>
              <Show when={title()}>
                {(label) => (
                  <Badge class="agent-role-badge" title={label()}>
                    <span dir="auto">{label()}</span>
                  </Badge>
                )}
              </Show>
            </span>
            <Show
              when={wait()}
              fallback={
                <span class={["agent-row-time", { "sidebar-guest-chat-state": guest() !== undefined || muted() }]}>
                  <Show when={guest()}>{(chat) => <SidebarGuestChatMarks chat={chat()} />}</Show>
                  <Show when={muted() && !guest()}>
                    <BellOff class="size-3.5" aria-hidden="true" />
                  </Show>
                  <span class="agent-row-time-text">{time()}</span>
                </span>
              }
            >
              {(current) => <SidebarWaitChip reason={current().reason} />}
            </Show>
          </span>
          <span class="agent-row-preview" dir="auto">
            {preview()}
          </span>
        </span>
        <Show when={rowProps.channel.unreadCount > 0}>
          <span class="sr-only">{t("sidebar.channel.unread", { count: rowProps.channel.unreadCount })}</span>
        </Show>
      </ContextMenu.Trigger>
      <Show
        when={!rowProps.channel.archived}
        fallback={
          <Show when={props.onRestoreChannel}>
            <SidebarDeletedChannelContextMenu channel={rowProps.channel} />
          </Show>
        }
      >
        <Show when={guest()} fallback={<SidebarChannelContextMenu channel={rowProps.channel} pinned={false} />}>
          {(chat) => <SidebarGuestChatContextMenu chatId={rowProps.channel.id} chat={chat()} pinned={false} />}
        </Show>
      </Show>
    </ContextMenu.Root>
  );
  return (
    /* biome-ignore lint/a11y/noStaticElementInteractions: Native drag belongs to the wrapper around the accessible button. */
    <div
      class={[
        "sidebar-agent-item",
        {
          "sidebar-agent-item-dragging": draggedChatId() === rowProps.channel.id,
          "sidebar-drag-shifting": dragOffset(rowProps.channel.id).y !== 0,
          "sidebar-drop-line-before": chatDropPlacement(rowProps.channel.id) === "before",
          "sidebar-drop-line-after": chatDropPlacement(rowProps.channel.id) === "after",
        },
      ]}
      style={`--sidebar-drag-y: ${dragOffset(rowProps.channel.id).y}px;`}
      data-chat-id={rowProps.waiting || rowProps.top ? undefined : rowProps.channel.id}
      draggable={draggable() ? "true" : "false"}
      onDragStart={(event: DragEvent & { currentTarget: HTMLElement }) => startChatDragging(event, rowProps.channel.id)}
      onDragEnd={endChatDragging}
    >
      <Show
        when={wait()}
        fallback={
          <SidebarNameTooltip
            name={shownName()}
            title={title()}
            preview={preview()}
            detail={stateLabel()}
            menuOpen={menuOpen()}
          >
            {row()}
          </SidebarNameTooltip>
        }
      >
        {(current) => (
          <SidebarWaitTooltip
            wait={current()}
            menuOpen={menuOpen()}
            name={props.compact ? rowProps.channel.name : undefined}
          >
            {row()}
          </SidebarWaitTooltip>
        )}
      </Show>
    </div>
  );
}
