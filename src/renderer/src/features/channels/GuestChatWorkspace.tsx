import type { CentralAuthUser } from "@codebot/contracts/ipc";
import { Button, LoaderCircle, MessageCircle, WifiOff } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, Match, Show, Switch, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { useServerScope } from "../servers/server-scope";
import { useServers } from "../servers/servers-context";
import { serversPort } from "../servers/servers-port";
import { useChannels } from "./channels-context";
import { guestHostName, guestUpdateText } from "./GuestChatParts";
import { createGuestChatLoad } from "./guest-chat-load";
import { guestChatPhase, rememberedGuestHostName } from "./guest-chat-state";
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

export function GuestChatWorkspace(props: { account: () => CentralAuthUser }) {
  const { t } = useText();
  const { activeServer } = useServers();
  const scope = useServerScope();
  const channels = useChannels();
  const [removing, setRemoving] = createSignal(false);
  const load = createGuestChatLoad({
    serverId: () => activeServer()?.id,
    read: () => window.codebot.agent.chatGuestView(),
    key: () => {
      const server = activeServer();
      return server && server.state === "online" && scope.loaded()
        ? `${server.id}:${server.connectionSequence ?? 0}`
        : null;
    },
  });
  createEffect(
    () => (scope.loaded() ? (load.state.view?.channelId ?? null) : null),
    (channelId) => {
      if (channelId && untrack(() => channels.state.selectedId) !== channelId) void channels.open(channelId);
    },
  );
  const phase = createMemo(() =>
    guestChatPhase({
      state: activeServer()?.state ?? "connecting",
      issue: activeServer()?.issue?.code ?? null,
      workspaceLoaded: scope.loaded(),
      view: load.state.view,
      viewFailure: load.state.failure,
      removedFromList: channels.state.removed !== null,
    }),
  );
  const hostName = () =>
    guestHostName(load.state.view, rememberedGuestHostName(activeServer()?.id) ?? t("guest-chat.hostFallback"));
  const chatShown = () =>
    load.state.view !== null && (phase() === "ready" || (phase() === "offline" && channels.state.page !== null));
  async function takeOut(): Promise<void> {
    const server = activeServer();
    if (!server || removing()) return;
    setRemoving(true);
    try {
      await serversPort().servers.remove(server.id);
    } catch {
      actionToast.error(t("guest-chat.removed.failed"));
    } finally {
      setRemoving(false);
    }
  }
  return (
    <Switch>
      <Match when={chatShown()}>
        <Show when={load.state.view?.channelId} keyed>
          {(channelId) => (
            <Show when={load.state.view}>
              {(view) => <DesktopChannelConversation channelId={channelId} account={props.account} guest={{ view }} />}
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
            <Button type="button" variant="secondary" onClick={() => void load.reload()}>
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
