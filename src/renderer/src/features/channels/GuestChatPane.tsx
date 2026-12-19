import type { CentralAuthUser } from "@codebot/contracts/ipc";
import { Button, Clock3, LoaderCircle, MessageCircle, WifiOff } from "@codebot/ui";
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
    scope.view() !== null &&
    (phase() === "ready" ||
      ((phase() === "offline" || phase() === "connecting") && scope.controller.state.page !== null));
  const [retrying, setRetrying] = createSignal(false);
  async function retry(): Promise<void> {
    if (retrying()) return;
    setRetrying(true);
    await scope.retry().catch(() => undefined);
    setRetrying(false);
  }
  const tryAgain = () => (
    <Button type="button" variant="secondary" loading={retrying()} onClick={() => void retry()}>
      {t("common.tryAgain")}
    </Button>
  );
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
          action={tryAgain()}
        />
      </Match>
      <Match when={phase() === "silent"}>
        <GuestChatNotice
          icon={<WifiOff aria-hidden="true" />}
          title={t("guest-chat.silent.title", { host: hostName() })}
          body={t("guest-chat.silent.body")}
          action={tryAgain()}
        />
      </Match>
      <Match when={phase() === "waiting"}>
        <GuestChatNotice
          icon={<Clock3 aria-hidden="true" />}
          title={t("guest-chat.waiting.title", { host: hostName() })}
          body={t("guest-chat.waiting.body")}
          action={tryAgain()}
        />
      </Match>
      <Match when={phase() === "failed"}>
        <GuestChatNotice
          icon={<MessageCircle aria-hidden="true" />}
          title={t("guest-chat.failed.title")}
          body={t("guest-chat.failed.body")}
          action={tryAgain()}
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
