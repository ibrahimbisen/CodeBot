import type { ServerSummary } from "@codebot/contracts/ipc";
import { BellOff, buttonVariants, CloudOff, ContextMenu } from "@codebot/ui";
import { createSignal, Show } from "solid-js";
import { useText } from "../../text";
import { ChannelAvatar } from "../channels/ChannelAvatar";
import { type ServerActionCallbacks, ServerActionItems } from "../servers/ServerActionItems";
import { SidebarRowTooltip } from "./SidebarRowTooltip";

export interface SidebarGuestChat {
  server: ServerSummary;
  name: string;
  hostName: string | null;
}

const GUEST_ROW_TOOLTIP_OPEN_DELAY = 150;

export function guestChatHostOffline(server: Pick<ServerSummary, "state" | "issue">): boolean {
  return server.state === "offline" || server.state === "error" || server.issue?.code === "network_unavailable";
}

export function SidebarGuestChatRow(
  rowProps: ServerActionCallbacks & {
    chat: SidebarGuestChat;
    active: boolean;
    onSelect: (serverId: string) => void;
  },
) {
  const { t } = useText();
  const [menuOpen, setMenuOpen] = createSignal(false);
  const host = () => rowProps.chat.hostName?.trim() || t("guest-chat.hostFallback");
  const offline = () => guestChatHostOffline(rowProps.chat.server);
  const muted = () => rowProps.chat.server.notificationsMuted;
  const fullName = () => t("guest-chat.row.label", { name: rowProps.chat.name, host: host() });
  const preview = () =>
    offline() ? t("guest-chat.row.offline", { host: host() }) : t("guest-chat.row.preview", { host: host() });
  return (
    <div class="sidebar-agent-item sidebar-guest-chat-item">
      <SidebarRowTooltip
        openDelay={GUEST_ROW_TOOLTIP_OPEN_DELAY}
        menuOpen={menuOpen()}
        class="sidebar-name-tooltip"
        content={
          <span class="sidebar-name-tooltip-heading">
            <span class="sidebar-name-tooltip-name" dir="auto">
              {fullName()}
            </span>
          </span>
        }
      >
        <ContextMenu.Root modal={false} onOpenChange={setMenuOpen}>
          <ContextMenu.Trigger
            as="button"
            type="button"
            class={[
              buttonVariants({ variant: "ghost" }),
              "agent-row channel-row sidebar-guest-chat-row",
              { "agent-row-active": rowProps.active, "sidebar-guest-chat-offline": offline() },
            ]}
            aria-label={`${fullName()}${offline() ? `. ${preview()}` : ""}${muted() ? `. ${t("guest-chat.row.muted")}` : ""}`}
            aria-pressed={rowProps.active ? "true" : "false"}
            data-cuelume-navigate=""
            onClick={() => rowProps.onSelect(rowProps.chat.server.id)}
          >
            <span class="agent-row-avatar">
              <ChannelAvatar
                members={[]}
                agents={[]}
                layout="cluster"
                channelId={rowProps.chat.server.id}
                name={rowProps.chat.name}
                host={{
                  memberId: `host:${rowProps.chat.server.id}`,
                  name: rowProps.chat.hostName?.trim().slice(0, 1) || undefined,
                }}
              />
            </span>
            <span class="agent-row-copy">
              <span class="agent-row-heading">
                <span class="agent-row-title sidebar-guest-chat-title">
                  <strong dir="auto">{rowProps.chat.name}</strong>
                  <span class="sidebar-guest-chat-host" dir="auto">
                    · {host()}
                  </span>
                </span>
                <Show when={offline() || muted()}>
                  <span class="agent-row-time sidebar-guest-chat-state" aria-hidden="true">
                    <Show when={muted()}>
                      <BellOff class="size-3.5" />
                    </Show>
                    <Show when={offline()}>
                      <CloudOff class="size-3.5" />
                    </Show>
                  </span>
                </Show>
              </span>
              <span class="agent-row-preview" dir="auto">
                {preview()}
              </span>
            </span>
          </ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content class="agent-context-menu" aria-label={t("guest-chat.rail.actions")}>
              <ServerActionItems
                menu={ContextMenu}
                guestChat
                server={rowProps.chat.server}
                trigger={() => null}
                onSetMuted={rowProps.onSetMuted}
                onLeave={rowProps.onLeave}
              />
            </ContextMenu.Content>
          </ContextMenu.Portal>
        </ContextMenu.Root>
      </SidebarRowTooltip>
    </div>
  );
}
