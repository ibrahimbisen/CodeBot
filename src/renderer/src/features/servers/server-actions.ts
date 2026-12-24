import type { ServerSummary } from "@codebot/contracts/ipc";
import { classifyFailure } from "@codebot/telemetry";
import type { ServerActionCallbacks } from "@codebot/ui/features/servers/ServerActionItems";
import type { HiddenServer } from "@codebot/ui/features/servers/ServerRail";
import { useText } from "@codebot/ui/text";
import { actionToast } from "../../action-toast";
import { usePlatform } from "../../platform";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useSettings } from "../settings/settings-context";
import { isGuestChatServer, serverSupportsCapability } from "./server-capabilities";
import { serverNamesWithOwners, serverOwnerNames } from "./server-owner-names";
import { useServerSelection } from "./server-selection";
import { useServerSettings } from "./server-settings";
import { useServers } from "./servers-context";

export function useServerActions() {
  const platform = usePlatform();
  const advanced = useAdvancedFeatures();
  const { t, errorMessage } = useText();
  const {
    servers,
    setServerMuted,
    setAddServerOpen,
    setCreateLocalServerOpen,
    localServerHidden,
    setLocalServerHidden,
    setServerHidden,
    reorderServers,
    retryUnreachableServer,
  } = useServers();
  const { selectServer, openServerChat } = useServerSelection();
  const { openRemoteDesktopWindow } = useRemoteDesktop();
  const { openServerSettings, requestLeaveServer, requestRestartServer } = useServerSettings();
  const { openNotificationLevels } = useSettings();

  function remoteServers(): ServerSummary[] {
    return servers().filter((server) => server.kind === "remote");
  }

  function isHidden(server: ServerSummary): boolean {
    if (server.hidden === true) return true;
    return (
      server.kind === "local" && localServerHidden() && remoteServers().some((remote) => !isGuestChatServer(remote))
    );
  }

  function shown(server: ServerSummary): boolean {
    return server.active || !isHidden(server);
  }

  function allServers(): ServerSummary[] {
    return [
      ...servers().filter((server) => server.kind === "local"),
      ...remoteServers().filter((server) => !isGuestChatServer(server)),
    ];
  }

  function named(): ServerSummary[] {
    const all = allServers();
    const names = serverNamesWithOwners(all, serverOwnerNames(), {
      own: (name) => t("server.name.own", { name }),
      withOwner: (name, owner) => t("server.name.withOwner", { name, owner }),
    });
    return all.map((server) => {
      const name = names.get(server.id) ?? server.name;
      return name === server.name ? server : { ...server, name };
    });
  }

  function orderedServers(): ServerSummary[] {
    return named().filter(shown);
  }

  function reorder(visibleIds: string[]): void {
    const visible = new Set(visibleIds);
    let index = 0;
    const serverIds = remoteServers().map((server) =>
      visible.has(server.id) ? (visibleIds[index++] ?? server.id) : server.id,
    );
    void reorderServers(serverIds);
  }

  function selectFailed(error: unknown): void {
    actionToast.error(t("server.select.failedTitle"), {
      ...{
        description: errorMessage(error, t("server.select.failedDescription")),
      },
      report: { operation: "team", source: "action", cause_code: classifyFailure(error) },
    });
  }

  function select(serverId: string): void {
    void selectServer(serverId).catch(selectFailed);
  }

  function add(): void {
    if (platform.landingPreview) return;
    setAddServerOpen(true);
  }

  const createLocal = platform.landingPreview ? undefined : () => setCreateLocalServerOpen(true);

  function hideFailed(server: ServerSummary, hidden: boolean, error: unknown): void {
    actionToast.error(t(hidden ? "server.rail.hideFailed" : "server.rail.showFailed", { name: server.name }), {
      error,
      report: { operation: "team", source: "action", cause_code: classifyFailure(error) },
    });
  }

  async function changeAccountHidden(server: ServerSummary, hidden: boolean): Promise<void> {
    try {
      await setServerHidden(server.id, hidden);
    } catch (error) {
      hideFailed(server, hidden, error);
    }
  }

  function canHide(serverId: string): boolean {
    const server = servers().find((candidate) => candidate.id === serverId);
    if (!server || isHidden(server) || (server.hidden === undefined && server.kind !== "local")) return false;
    return allServers().some((candidate) => candidate.id !== serverId && !isHidden(candidate));
  }

  async function hide(serverId: string): Promise<void> {
    const server = servers().find((candidate) => candidate.id === serverId);
    if (!server || !canHide(serverId)) return;
    const others = orderedServers().filter((candidate) => candidate.id !== serverId);
    const other = others.find((candidate) => candidate.state === "online") ?? others[0];
    if (!other) return;
    if (server.active) {
      try {
        if (!(await selectServer(other.id))) return;
      } catch (error) {
        selectFailed(error);
        return;
      }
    }
    if (server.hidden === undefined) setLocalServerHidden(true);
    else await changeAccountHidden(server, true);
  }

  function show(server: ServerSummary): void {
    if (server.kind === "local") setLocalServerHidden(false);
    if (server.hidden === true) void changeAccountHidden(server, false);
  }

  function hiddenServers(): HiddenServer[] {
    return named()
      .filter(isHidden)
      .map((server) => ({
        id: server.id,
        name: server.name,
        logoUrl: server.logoUrl,
        ...(server.appearance === undefined ? {} : { appearance: server.appearance }),
        show: () => show(server),
      }));
  }

  function onThisComputer(serverId: string): boolean {
    return servers().some((server) => server.id === serverId && server.thisComputer === true);
  }

  const callbacks = {
    onRetryUnreachable: retryUnreachableServer,
    onSetMuted: (serverId, muted, durationMs) => void setServerMuted(serverId, muted, durationMs),
    onOpenNotificationSettings: openNotificationLevels,
    onOpenSettings: openServerSettings,
    onLeave: requestLeaveServer,
    onRemove: requestLeaveServer,
    canRemove: (serverId) => !onThisComputer(serverId),
    onDelete: requestLeaveServer,
    canDelete: onThisComputer,
    onRestart: requestRestartServer,
    canRestart: (serverId) => {
      if (onThisComputer(serverId)) return true;
      const server = servers().find((candidate) => candidate.id === serverId);
      return server?.state === "online" && serverSupportsCapability(server, "host-restart-v1");
    },
    onHide: (serverId) => void hide(serverId),
    canHide,
    onOpenRemoteWindow: openRemoteDesktopWindow ? (serverId) => void openRemoteDesktopWindow(serverId) : undefined,
    canOpenRemoteWindow: (serverId) => {
      const server = servers().find((candidate) => candidate.id === serverId);
      return (
        advanced.enabled("remoteDesktop") &&
        server?.kind === "remote" &&
        server.state === "online" &&
        serverSupportsCapability(server, "remote-desktop")
      );
    },
  } satisfies ServerActionCallbacks;

  return {
    allServers,
    orderedServers,
    reorder,
    select,
    openServerChat,
    add,
    createLocal,
    addCreatesServer: () => true,
    hiddenServers,
    callbacks,
  };
}
