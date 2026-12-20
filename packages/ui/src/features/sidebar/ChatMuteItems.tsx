import { Bell, BellOff, Button, ChevronRight, DropdownMenu } from "@codebot/ui";
import { For, Show } from "solid-js";
import { useText } from "../../text";
import type { ServerActionMenu } from "../servers/ServerActionItems";

/** The first 8:00 in the morning after `now` ("until tomorrow"). */
export function untilTomorrow(now: Date = new Date()): number {
  const end = new Date(now);
  end.setHours(8, 0, 0, 0);
  if (end.getTime() <= now.getTime() + 60_000) end.setDate(end.getDate() + 1);
  return end.getTime();
}

export const CHAT_MUTE_CHOICES = [
  { label: "sidebar.mute.for1Hour", until: (now: number) => now + 60 * 60_000 },
  { label: "sidebar.mute.untilTomorrow", until: (now: number) => untilTomorrow(new Date(now)) },
  { label: "sidebar.mute.untilTurnedOn", until: undefined },
] as const;

/**
 * The mute items of one chat, for a context menu or a dropdown menu: "Mute" with the 3 choices, or, while the chat
 * is muted, "Unmute" with the line "Muted". `onSetMuted(true, until)` has the end time in ms since 1970; none means
 * "until I turn it on".
 */
export function ChatMuteItems(props: {
  menu: ServerActionMenu;
  muted: boolean;
  /** The line under "Unmute", for example "Muted until 3:00 PM". */
  detail?: string | undefined;
  onSetMuted: (muted: boolean, until?: number) => void;
}) {
  const { t } = useText();
  const Menu = props.menu;
  return (
    <Show
      when={!props.muted}
      fallback={
        <Menu.Item class="server-rail-menu-detail-item" onSelect={() => props.onSetMuted(false)}>
          <Bell class="agent-context-icon size-4" aria-hidden="true" />
          <span class="server-rail-menu-label">
            <span>{t("sidebar.mute.unmute")}</span>
            <span class="server-rail-menu-detail">{props.detail ?? t("sidebar.mute.muted")}</span>
          </span>
        </Menu.Item>
      }
    >
      <Menu.Sub>
        <Menu.SubTrigger>
          <BellOff class="agent-context-icon size-4" aria-hidden="true" />
          <span>{t("sidebar.mute.mute")}</span>
          <ChevronRight class="agent-context-submenu-chevron size-4" aria-hidden="true" />
        </Menu.SubTrigger>
        <Menu.Portal>
          <Menu.SubContent class="ui-action-menu agent-context-menu" aria-label={t("sidebar.mute.mute")}>
            <For each={CHAT_MUTE_CHOICES}>
              {(choice) => (
                <Menu.Item onSelect={() => props.onSetMuted(true, choice.until?.(Date.now()))}>
                  <span>{t(choice.label)}</span>
                </Menu.Item>
              )}
            </For>
          </Menu.SubContent>
        </Menu.Portal>
      </Menu.Sub>
    </Show>
  );
}

/**
 * The "Mute" quick button of the settings page of a chat: a menu with the 3 choices, or, while the chat is muted,
 * "Unmute" (described as "Muted"), which turns the mute off.
 */
export function ChatMuteQuickAction(props: { muted: boolean; onSetMuted: (muted: boolean, until?: number) => void }) {
  const { t } = useText();
  return (
    <Show
      when={!props.muted}
      fallback={
        <Button
          type="button"
          variant="ghost"
          class="gs-quick-action"
          title={t("sidebar.mute.muted")}
          aria-description={t("sidebar.mute.muted")}
          onClick={() => props.onSetMuted(false)}
        >
          <Bell aria-hidden="true" />
          <span>{t("sidebar.mute.unmute")}</span>
        </Button>
      }
    >
      <DropdownMenu.Root placement="bottom-start" gutter={6}>
        <DropdownMenu.Trigger class="gs-quick-action">
          <BellOff aria-hidden="true" />
          <span>{t("sidebar.mute.mute")}</span>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content class="ui-action-menu agent-context-menu" aria-label={t("sidebar.mute.mute")}>
            <For each={CHAT_MUTE_CHOICES}>
              {(choice) => (
                <DropdownMenu.Item onSelect={() => props.onSetMuted(true, choice.until?.(Date.now()))}>
                  <span>{t(choice.label)}</span>
                </DropdownMenu.Item>
              )}
            </For>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
    </Show>
  );
}
