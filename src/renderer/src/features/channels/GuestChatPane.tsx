import type { CentralAuthUser } from "@codebot/contracts/ipc";
import { Button, LoaderCircle, MessageCircle, WifiOff } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, Match, Show, Switch } from "solid-js";
import { actionToast } from "../../action-toast";
import { serversPort } from "../servers/servers-port";
import { ChannelsControllerProvider } from "./channels-context";
import { guestUpdateText } from "./GuestChatParts";
import { type GuestChatScope, useGuestChats } from "./guest-chats-context";
import { DesktopChannelConversation } from "./WorkspaceChannelConversation";

function GuestChatNotice(props: { icon: JSX.Element; title: string; body?: string | undefined; action?: JSX.Element }) {
  return (
    <div class="channel-empty group-removed" role="status">
      {props.icon}
      <h2>{props.title}</h2>
      <Show when={props.body}>{(body) => <p>{body()}</p>}</Show>
      {props.action}
    </div>
  );
}

export function GuestChatPane(props: { account: () => CentralAuthUser }) {
  const { openScope } = useGuestChats();
  return (
    <Show when={openScope()} keyed>
      {(scope) => (
        <ChannelsControllerProvider controller={scope.controller}>
          <OpenGuestChat scope={scope} account={props.account} />
        </ChannelsControllerProvider>
      )}
    </Show>
  );
}

function OpenGuestChat(props: { scope: GuestChatScope; account: () => CentralAuthUser }) {
  const { t } = useText();
  const scope = props.scope;
  const [removing, setRemoving] = createSignal(false);
  const phase = scope.phase;
  const hostName = () => scope.hostName() ?? t("guest-chat.hostFallback");
  const chatShown = () =>
    scope.view() !== null && (phase() === "ready" || (phase() === "offline" && scope.controller.state.page !== null));
  async function takeOut(): Promise<void> {
    if (removing()) return;
    setRemoving(true);
    try {
      await serversPort().servers.remove(scope.serverId);
    } catch {
      actionToast.error(t("guest-chat.removed.failed"));
    } finally {
      setRemoving(false);
    }
  }
  return (
    <Switch>
      <Match when={chatShown()}>
        <Show when={scope.view()?.channelId} keyed>
          {(channelId) => (
            <Show when={scope.view()}>
              {(view) => (
                <DesktopChannelConversation channelId={channelId} account={props.account} guest={{ view, scope }} />
              )}
            </Show>
          )}
        </Show>
      </Match>
      <Match when={phase() === "removed"}>
        <GuestChatNotice
          icon={<MessageCircle aria-hidden="true" />}
          title={t("guest-chat.removed.title")}
          action={
            <Button type="button" variant="secondary" loading={removing()} onClick={() => void takeOut()}>
              {t("guest-chat.removed.button")}
            </Button>
          }
        />
      </Match>
      <Match when={phase() === "update"}>
        <GuestChatNotice
          icon={<MessageCircle aria-hidden="true" />}
          title={t("guest-chat.update.title")}
          body={guestUpdateText()}
        />
      </Match>
      <Match when={phase() === "offline"}>
        <GuestChatNotice
          icon={<WifiOff aria-hidden="true" />}
          title={t("guest-chat.offline.title", { host: hostName() })}
          body={t("guest-chat.offline.body")}
        />
      </Match>
      <Match when={phase() === "failed"}>
        <GuestChatNotice
          icon={<MessageCircle aria-hidden="true" />}
          title={t("guest-chat.failed.title")}
          action={
            <Button type="button" variant="secondary" onClick={() => void scope.reloadView()}>
              {t("common.retry")}
            </Button>
          }
        />
      </Match>
      <Match when={true}>
        <GuestChatNotice
          icon={<LoaderCircle class="animate-spin" aria-hidden="true" />}
          title={t("guest-chat.connecting")}
        />
      </Match>
    </Switch>
  );
}
