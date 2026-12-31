import type { ChannelGuests, ChannelGuestsInput, ServerGuest, ServerGuests } from "@codebot/contracts/ipc";
import {
  Alert,
  AlertDescription,
  Badge,
  buttonVariants,
  ConfirmDialog,
  CopyButton,
  DropdownMenu,
  Ellipsis,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemMedia,
  ItemTitle,
  SettingsSection,
  Trash2,
  UserPlus,
} from "@codebot/ui";
import { PersonAvatar } from "@codebot/ui/features/channels/PersonAvatar";
import { useText } from "@codebot/ui/text";
import { createEffect, createStore, For, Show, untrack } from "solid-js";
import { createShareLink, ShareLinkChoices, ShareLinkToggle } from "../people/ShareLinkButtons";
import { serverRoleCanAdminister } from "./server-capabilities";
import type { ServerSettingsSectionHost } from "./server-settings-section";

export interface ServerGuestsOptions {
  list: () => Promise<ServerGuests>;
  act: (input: ChannelGuestsInput) => Promise<ChannelGuests>;
}

interface GuestsState {
  guests: ServerGuest[];
  links: Record<string, string>;
  asking: { kind: "make-member" | "remove"; guest: ServerGuest } | null;
  error: string | null;
}

export function ServerGuestsSection(props: { host: ServerSettingsSectionHost }) {
  const { t, errorMessage } = useText();
  const { host } = props;
  const [state, setState] = createStore<GuestsState>({ guests: [], links: {}, asking: null, error: null });
  let generation = 0;
  const options = () => host.props.serverGuests;
  const visible = () =>
    Boolean(options()) &&
    host.configured() &&
    serverRoleCanAdminister(host.props.server) &&
    (state.guests.length > 0 || state.error !== null);
  async function load(): Promise<void> {
    const source = options();
    if (!source) return;
    const current = ++generation;
    try {
      const answer = await source.list();
      if (current !== generation) return;
      setState((draft) => {
        draft.guests = answer.guests;
        draft.error = null;
      });
    } catch (cause) {
      if (current !== generation) return;
      setState((draft) => {
        draft.error = errorMessage(cause, t("server.guests.failed"));
      });
    }
  }
  createEffect(
    () => host.props.server.id,
    () => {
      setState((draft) => {
        Object.assign(draft, { guests: [], links: {}, asking: null, error: null });
      });
      untrack(() => void load());
    },
  );
  createEffect(
    () => JSON.stringify(host.props.members.map((member) => member.id)),
    (members, previous) => {
      if (previous !== undefined && previous !== members) untrack(() => void load());
    },
  );
  async function confirm(): Promise<void> {
    const asking = state.asking;
    const source = options();
    if (!asking || !source) return;
    const { guest, kind } = asking;
    setState((draft) => {
      draft.error = null;
    });
    try {
      const answer = await source.act({ channelId: guest.channelId, action: kind, memberId: guest.memberId });
      setState((draft) => {
        draft.asking = null;
        if (answer.memberInviteUrl) draft.links[guest.memberId] = answer.memberInviteUrl;
      });
      await load();
    } catch (cause) {
      setState((draft) => {
        draft.asking = null;
        draft.error = errorMessage(cause, t("server.guests.failed"));
      });
    }
  }
  const chat = (guest: ServerGuest) =>
    guest.chatName ? t("server.guests.inChat", { chat: guest.chatName }) : t("server.guests.inOneChat");
  return (
    <Show when={visible()}>
      <SettingsSection title={t("server.guests.title")} description={t("server.guests.description")}>
        <Show when={state.error}>
          {(message) => (
            <Alert tone="danger" role="alert">
              <AlertDescription>{message()}</AlertDescription>
            </Alert>
          )}
        </Show>
        <ItemGroup class="settings-modal-card server-settings-members-list">
          <For each={state.guests} keyed={(guest) => `${guest.channelId}:${guest.memberId}`}>
            {(guest) => (
              <GuestRow
                guest={guest()}
                chat={chat(guest())}
                link={state.links[guest().memberId]}
                mount={host.menuMount()}
                onAsk={(kind) =>
                  setState((draft) => {
                    draft.asking = { kind, guest: guest() };
                  })
                }
              />
            )}
          </For>
        </ItemGroup>
      </SettingsSection>
      <Show when={state.asking}>
        {(asking) => (
          <ConfirmDialog
            open
            initialFocus="cancel"
            tone={asking().kind === "remove" ? "destructive" : "default"}
            title={
              asking().kind === "remove"
                ? t("server.guests.removeTitle", { name: asking().guest.name })
                : t("server.guests.makeTitle", { name: asking().guest.name })
            }
            description={
              asking().kind === "remove"
                ? t("server.guests.removeBody")
                : t("server.guests.makeBody", { name: asking().guest.name })
            }
            confirmLabel={asking().kind === "remove" ? t("server.guests.remove") : t("server.guests.makeConfirm")}
            onCancel={() =>
              setState((draft) => {
                draft.asking = null;
              })
            }
            onConfirm={confirm}
          />
        )}
      </Show>
    </Show>
  );
}

function GuestRow(props: {
  guest: ServerGuest;
  chat: string;
  link: string | undefined;
  mount: HTMLElement | undefined;
  onAsk: (kind: "make-member" | "remove") => void;
}) {
  const { t } = useText();
  const share = createShareLink({
    link: () => props.link ?? "",
    chatName: () => props.guest.chatName ?? t("channel.group.invite.thisChat"),
    email: () => props.guest.email,
  });
  return (
    <>
      <Item class="server-settings-member-row">
        <ItemMedia>
          <PersonAvatar
            person={{ memberId: props.guest.memberId, name: props.guest.name, avatarUrl: props.guest.avatarUrl }}
          />
        </ItemMedia>
        <ItemContent>
          <ItemTitle>{props.guest.name}</ItemTitle>
          <ItemDescription class="server-settings-member-meta">{props.guest.email}</ItemDescription>
          <ItemDescription class="server-settings-member-meta">{props.chat}</ItemDescription>
        </ItemContent>
        <ItemActions class="server-settings-member-actions">
          <Show when={props.guest.memberInvited}>
            <Badge variant="success-light">{t("server.guests.invited")}</Badge>
          </Show>
          <Show when={props.link}>
            {(link) => (
              <>
                <CopyButton
                  size="sm"
                  variant="secondary"
                  value={link()}
                  label={t("server.invite.copyLink")}
                  aria-label={t("server.guests.copyFor", { name: props.guest.name })}
                />
                <ShareLinkToggle share={share} />
              </>
            )}
          </Show>
          <DropdownMenu.Root placement="bottom-end" gutter={4} modal={false}>
            <DropdownMenu.Trigger
              class={`${buttonVariants({ variant: "ghost", size: "icon-sm" })} ui-icon-button server-settings-member-menu-trigger`}
              aria-label={t("server.members.actionsFor", { name: props.guest.name })}
            >
              <Ellipsis aria-hidden="true" />
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal mount={props.mount ?? document.body}>
              <DropdownMenu.Content class="server-settings-member-menu">
                <Show when={!props.guest.memberInvited}>
                  <DropdownMenu.Item onSelect={() => props.onAsk("make-member")}>
                    <UserPlus aria-hidden="true" />
                    {t("server.guests.makeMember")}
                  </DropdownMenu.Item>
                </Show>
                <DropdownMenu.Item class="ui-action-menu-danger" onSelect={() => props.onAsk("remove")}>
                  <Trash2 aria-hidden="true" />
                  {t("server.guests.remove")}
                </DropdownMenu.Item>
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>
        </ItemActions>
      </Item>
      <Show when={props.link}>
        <ItemDescription class="server-settings-member-meta">{t("server.guests.invitation")}</ItemDescription>
        <ShareLinkChoices share={share} />
      </Show>
    </>
  );
}
