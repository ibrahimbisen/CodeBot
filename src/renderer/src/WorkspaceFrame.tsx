import type { ServerSummary } from "@codebot/contracts/ipc";
import { AmbientMotion, useAmbientMotion } from "@codebot/ui/ambient-motion";
import { RemoteCompatibilityScreen } from "@codebot/ui/features/remote-desktop/RemoteCompatibilityScreen";
import type { JSX } from "@solidjs/web";
import { omit, type ParentProps, Show } from "solid-js";
import { type WindowPage, windowPageKind } from "./features/window/window-page-context";
import { useLayout } from "./layout";
import { LEFT_PANEL_COMPACT } from "./layout-constants";
import { usePlatform } from "./platform";
import { WorkspaceLeftPanelResizer } from "./WorkspaceLeftPanelResizer";

type WorkspaceFrameProps = ParentProps<
  {
    compact: boolean;
    hidden?: boolean;
    blockedServer: ServerSummary | null;
    onRetryServer: (serverId: string) => Promise<void>;
    left: JSX.Element;
    windowPage: WindowPage;
    page?: JSX.Element;
    connection?: JSX.Element;
    initialLoading?: boolean;
    after?: JSX.Element;
    guestChat?: boolean;
  } & Omit<JSX.HTMLAttributes<HTMLDivElement>, "children">
>;

export function WorkspaceFrame(props: WorkspaceFrameProps) {
  const platform = usePlatform();
  const layout = useLayout();
  const pageOpen = () => windowPageKind(props.windowPage) !== "agents";
  const ambientMotion = useAmbientMotion();
  const coveredMotion = () => ambientMotion() && !pageOpen();
  const rest = omit(
    props,
    "compact",
    "hidden",
    "blockedServer",
    "onRetryServer",
    "left",
    "windowPage",
    "page",
    "after",
    "children",
    "connection",
    "initialLoading",
    "guestChat",
    "class",
  );

  const compactWidth = () => props.guestChat === true || (props.compact && (!pageOpen() || layout.leftPanelNarrow()));
  const leftPanelWidth = () => {
    return compactWidth() ? LEFT_PANEL_COMPACT : layout.leftPanelWidth();
  };

  const blockedContent = () => (
    <Show when={props.blockedServer} keyed fallback={props.children}>
      {(server) => <RemoteCompatibilityScreen server={server} onRetry={() => props.onRetryServer(server.id)} />}
    </Show>
  );

  return (
    <div
      {...rest}
      ref={platform.setAppFrameElement}
      data-window-page={props.windowPage}
      data-window-page-kind={windowPageKind(props.windowPage)}
      class={[
        "app-frame",
        props.class,
        {
          "app-frame-sidebar-compact": props.compact,
          "app-frame-sidebar-closed": layout.sidebarClosed() || props.guestChat === true,
          "app-frame-guest-chat": props.guestChat === true,
          "app-frame-edge": platform.appInfo() !== null,
          "app-frame-with-server-rail": layout.serverRailVisible() || props.guestChat === true,
          "app-frame-page-open": pageOpen(),
          "app-frame-platform-darwin": platform.appInfo()?.platform === "darwin",
          "app-frame-tall-window-buttons": platform.appInfo()?.tallWindowButtons === true,
        },
      ]}
      aria-hidden={props.hidden ? "true" : undefined}
      style={`--left-panel-width: ${leftPanelWidth()}px`}
    >
      <AmbientMotion when={coveredMotion()}>{props.left}</AmbientMotion>
      <WorkspaceLeftPanelResizer />
      <div
        class="app-frame-panes server-connection-workspace"
        inert={pageOpen()}
        aria-hidden={pageOpen() ? "true" : undefined}
      >
        <AmbientMotion when={coveredMotion()}>
          {props.connection}
          <div class="server-connection-content" hidden={props.initialLoading && !props.blockedServer}>
            {blockedContent()}
          </div>
        </AmbientMotion>
      </div>
      <Show when={pageOpen()}>
        <div class="conversation-panel window-page">{props.page}</div>
      </Show>
      {props.after}
    </div>
  );
}
