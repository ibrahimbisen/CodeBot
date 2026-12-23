import { NotificationObserver } from "@codebot/ui";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import { RemoteWindowEnded } from "@codebot/ui/features/remote-desktop/RemoteWindowEnded";
import { useText } from "@codebot/ui/text";
import { Toaster } from "@codebot/ui/toast";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, onSettled, Show, untrack } from "solid-js";
import { reportNotification } from "../../error-reports";
import { I18nProvider } from "../../i18n-context";
import { PlatformProvider, usePlatform } from "../../platform";
import { ServersProvider, useServers } from "../servers/servers-context";
import { QuitShortcutHint } from "../window/QuitShortcutHint";
import { RemoteDesktopProvider, useRemoteDesktop } from "./remote-desktop-context";
import { remoteStreamSettings } from "./remote-stream-preference";
import type { RemoteWindowTarget } from "./remote-window-target";
import { tauriRemoteFullscreen } from "./tauri-remote-fullscreen";
import { type RemoteWindowSelf, tauriRemoteWindowSelf } from "./tauri-remote-window";

export function RemoteWindowApp(props: { target: RemoteWindowTarget }): JSX.Element {
  const self = tauriRemoteWindowSelf();
  return (
    <NotificationObserver onShown={reportNotification}>
      <PlatformProvider>
        <I18nProvider>
          <ServersProvider>
            <RemoteDesktopProvider>
              <Show when={self}>{(own) => <RemoteWindowView self={own()} serverId={props.target.serverId} />}</Show>
              <QuitShortcutHint />
            </RemoteDesktopProvider>
          </ServersProvider>
        </I18nProvider>
      </PlatformProvider>
      <Toaster onToastShown={reportNotification} />
    </NotificationObserver>
  );
}

export function RemoteWindowView(props: { self: RemoteWindowSelf; serverId: string }): JSX.Element {
  const { t } = useText();
  const platform = usePlatform();
  const { servers, serversLoaded } = useServers();
  const remote = useRemoteDesktop();
  const [started, setStarted] = createSignal(false);
  let starting = false;
  let fitted = false;

  const server = createMemo(() => servers().find((item) => item.id === props.serverId));
  const name = createMemo(() => server()?.name ?? "");
  const system = () => platform.appInfo()?.platform ?? "darwin";

  const open = () => remote.takeRemoteDesktop(props.serverId).catch(() => undefined);
  const disconnect = () => remote.disconnectRemoteDesktopWorkspace(false);
  const close = () =>
    void disconnect()
      .catch(() => undefined)
      .then(() => props.self.close());
  const moveBack = () =>
    void disconnect()
      .catch(() => undefined)
      .then(() => props.self.moveBack());

  onSettled(() => props.self.onCloseRequest(close));

  createEffect(
    () => serversLoaded() && platform.appInfo() !== null,
    (loaded) => {
      if (!loaded || starting) return;
      starting = true;
      void props.self
        .ready()
        .then(open)
        .finally(() => setStarted(true));
    },
  );

  createEffect(name, (title) => {
    if (title) document.title = title;
  });

  createEffect(
    () => {
      const session = remote.remoteDesktopWorkspaceSession();
      return session?.displays.find((item) => item.id === session.selectedDisplayId) ?? session?.displays[0];
    },
    (display) => {
      if (!display || fitted) return;
      fitted = true;
      props.self.fit(display.width, display.height);
    },
  );

  const retry = () => void open();

  return (
    <Show
      when={remote.remoteDesktopWorkspaceServer()}
      fallback={
        <Show when={started()}>
          <RemoteWindowEnded
            platform={system()}
            name={name()}
            title={
              server()?.state === "online" ? t("remoteDesktop.window.endedTitle") : t("remoteDesktop.hostOfflineTitle")
            }
            message={
              server()?.state === "online"
                ? t("remoteDesktop.window.endedMessage", { name: name() })
                : t("remoteDesktop.hostOfflineMessage")
            }
            canRetry={server()?.state === "online"}
            onRetry={retry}
            onClose={close}
          />
        </Show>
      }
    >
      {(current) => (
        <RemoteDesktopWorkspace
          fullscreen={untrack(() => tauriRemoteFullscreen(system()))}
          visible
          platform={system()}
          server={current()}
          session={remote.remoteDesktopWorkspaceSession()}
          connecting={remote.remoteDesktopConnectingServerId() === current().id}
          connectionError={remote.remoteDesktopConnectionError()}
          connectionErrorCode={remote.remoteDesktopConnectionErrorCode()}
          onHide={moveBack}
          ownWindow={{ onMoveBack: moveBack, onClose: close }}
          onViewerState={remote.reportRemoteDesktopViewerState}
          reconnecting={remote.remoteDesktopReconnectReason()}
          onDisconnect={async () => {
            await disconnect();
            await props.self.close();
          }}
          onRetry={remote.retryRemoteDesktopWorkspace}
          onSelectDisplay={remote.selectRemoteDesktopDisplay}
          streamSettings={remoteStreamSettings(current().id)}
          onStreamSettingsChange={(settings) => void remote.changeRemoteStreamSettings(current().id, settings)}
        />
      )}
    </Show>
  );
}
