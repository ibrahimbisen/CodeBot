import type { HostStatus, ServerConnectionIssueCode, ServerSummary } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Badge,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemMedia,
  ItemTitle,
  Monitor,
  SettingsSection,
  Text,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";
import { RemoteControlPolicySection } from "./RemoteControlPolicySection";
import { RemoteDesktopSetup } from "./RemoteDesktopSetup";
import { RemoteLockedAccessField } from "./RemoteLockedAccessField";
import { RemoteToolsPolicySection } from "./RemoteToolsPolicySection";
import { hostIsOlder, serverSupportsCapability } from "./server-capabilities";

const ISSUE_TITLES = {
  client_update_required: "server.desktop.clientUpdateRequired",
  host_update_required: "server.desktop.hostUpdateRequired",
  protocol_error: "server.desktop.connectionUnavailable",
  server_safe_mode: "server.desktop.connectionUnavailable",
  authentication_required: "server.desktop.connectionUnavailable",
  network_unavailable: "server.desktop.connectionUnavailable",
} as const satisfies Record<ServerConnectionIssueCode, AppTextKey>;
const REMOTE_HOST_GATEWAY_NAME = "CodeBot Remote Host Gateway";

function localComponentStatusKey(status: HostStatus | null | undefined): AppTextKey {
  if (status?.remoteDesktopReady) return "server.desktop.componentInstalled";
  if (status?.remoteDesktopNeedsX11Session) return "server.desktop.needsX11Session";
  return "server.desktop.componentNotInstalled";
}

export function ServerDesktopPanel(props: {
  server: ServerSummary;
  platform: "darwin" | "win32" | "linux";
  hostStatus: HostStatus | null | undefined;
  menuMount?: HTMLElement | undefined;
}) {
  const { t, sourceText } = useText();

  const local = () => props.server.kind === "local";
  const status = () => {
    const server = props.server;
    if (server.issue) {
      return {
        title: t(ISSUE_TITLES[server.issue.code]),
        message: sourceText(server.issue.message),
      };
    }
    if (server.state !== "online") {
      return {
        title: t("server.desktop.hostOffline"),
        message: t("server.desktop.hostOfflineDescription"),
      };
    }
    if (!serverSupportsCapability(server, "remote-desktop")) {
      return hostIsOlder(server)
        ? {
            title: t("server.desktop.hostUpdateRequired"),
            message: t("server.desktop.hostUpdateDescription"),
          }
        : {
            title: t("server.desktop.notOffered"),
            message: t("remoteDesktop.computers.block.notOffered"),
          };
    }
    return server.remoteDesktopAvailable
      ? {
          title: t("server.desktop.serviceAvailable"),
          message: t("server.desktop.serviceAvailablePolicyDescription"),
          offered: true,
          available: true,
        }
      : {
          title: t("server.desktop.serviceNotReady"),
          message: t("server.desktop.serviceNotReadyDescription"),
          offered: true,
        };
  };

  function remoteDesktopConnection() {
    return (
      <Item size="spacious">
        <ItemMedia class="server-settings-desktop-icon">
          <Monitor />
        </ItemMedia>
        <ItemContent>
          <ItemTitle>{t("server.desktop.remoteControl")}</ItemTitle>
          <ItemDescription class="server-settings-desktop-description">{status().message}</ItemDescription>
          <Badge
            class="server-settings-desktop-status"
            variant={status().available ? "success-light" : "warning-light"}
          >
            {status().title}
          </Badge>
        </ItemContent>
        <Show when={status().offered}>
          <ItemActions class="server-settings-desktop-hint">
            <Text as="span" variant="caption" tone="muted">
              {t("server.desktop.startHint")}
            </Text>
          </ItemActions>
        </Show>
      </Item>
    );
  }

  return (
    <SettingsSection title={t("server.desktop.accessTitle")}>
      <Show when={local() || status().offered}>
        <RemoteDesktopSetup server={props.server} platform={props.platform} />
      </Show>
      <ItemGroup class="settings-modal-card server-settings-desktop-card">
        <Show when={local()} fallback={remoteDesktopConnection()}>
          <Item size="spacious">
            <ItemMedia class="server-settings-desktop-icon">
              <Monitor />
            </ItemMedia>
            <ItemContent>
              <ItemTitle>{REMOTE_HOST_GATEWAY_NAME}</ItemTitle>
              <ItemDescription class="server-settings-desktop-description">
                {t("server.desktop.gatewayPolicyDescription")}
              </ItemDescription>
            </ItemContent>
            <ItemActions class="server-settings-desktop-meta">
              <Badge variant={props.hostStatus?.remoteDesktopReady ? "success-light" : "warning-light"}>
                {t(localComponentStatusKey(props.hostStatus))}
              </Badge>
              <Text as="span" variant="caption" tone="muted">
                {t("server.desktop.sessions", {
                  unattended: props.hostStatus?.remoteDesktopUnattended
                    ? t("server.desktop.unattendedEnabled")
                    : t("server.desktop.unattendedUnavailable"),
                  active: props.hostStatus?.remoteDesktopActiveSessions ?? 0,
                  max: props.hostStatus?.remoteDesktopMaxSessions ?? 4,
                })}
              </Text>
            </ItemActions>
          </Item>
        </Show>
      </ItemGroup>
      <Show when={!local() && props.server.role === "owner" && status().offered}>
        <RemoteLockedAccessField server={props.server} />
      </Show>
      <Show when={local()}>
        <RemoteControlPolicySection
          activeSessions={props.hostStatus?.remoteDesktopActiveSessions ?? 0}
          menuMount={props.menuMount}
        />
        <RemoteToolsPolicySection menuMount={props.menuMount} />
      </Show>
    </SettingsSection>
  );
}
