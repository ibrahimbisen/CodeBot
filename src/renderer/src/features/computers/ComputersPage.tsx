import type { MachineMetrics } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, createStore, onSettled, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { usePlatform } from "../../platform";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useRemoteDesktop } from "../remote-desktop/remote-desktop-context";
import { useServers } from "../servers/servers-context";
import { createPageHeaderFrame } from "../window/page-header-frame";
import { useWindowPage } from "../window/window-page-context";
import { ComputersPageView } from "./ComputersPageView";
import {
  COMPUTER_STATS_REFRESH_MS,
  type ComputerPlatform,
  type ComputerRow,
  computerStats,
  computerStatsReadable,
  isThisComputer,
  orderComputers,
  remoteDesktopBlock,
} from "./computers-model";
import { computersPort } from "./computers-port";

export function ComputersPage(): JSX.Element {
  const { t, errorMessage } = useText();
  const platform = usePlatform();
  const windowPage = useWindowPage();
  const advanced = useAdvancedFeatures();
  const { servers, refreshServers, setServerUsageHandoff } = useServers();
  const { openRemoteDesktopWorkspace, remoteDesktopConnectingServerId } = useRemoteDesktop();
  const headerFrame = createPageHeaderFrame();
  const [readings, setReadings] = createStore<Record<string, MachineMetrics | null>>({});
  const [turningOn, setTurningOn] = createSignal(false);
  const [checking, setChecking] = createSignal(false);
  const pending = new Map<string, Promise<void>>();
  let lastRefreshAt = 0;

  const remoteDesktopOn = () => !platform.landingPreview && advanced.enabled("remoteDesktop");
  const localPlatform = (): ComputerPlatform | null => platform.appInfo()?.platform ?? null;
  const readableIds = createMemo(() =>
    servers()
      .filter(computerStatsReadable)
      .map((server) => server.id),
  );

  function read(serverId: string): Promise<void> {
    const running = pending.get(serverId);
    if (running) return running;
    const reading = computersPort()
      .storage.getMachineMetrics(serverId)
      .then(
        (metrics) => metrics,
        () => null,
      )
      .then((metrics) => {
        pending.delete(serverId);
        setReadings((state) => {
          state[serverId] = metrics;
        });
      });
    pending.set(serverId, reading);
    return reading;
  }

  function refresh(): void {
    if (document.hidden) return;
    lastRefreshAt = Date.now();
    for (const serverId of untrack(readableIds)) void read(serverId);
  }

  async function checkAgain(): Promise<void> {
    if (checking()) return;
    setChecking(true);
    try {
      const port = computersPort();
      await port.auth.refreshServers().catch(() => undefined);
      const unreachable = untrack(servers).filter(
        (server) => !isThisComputer(server) && (server.state === "offline" || server.state === "error"),
      );
      await Promise.all(unreachable.map((server) => port.servers.retryConnection(server.id).catch(() => undefined)));
      await refreshServers();
      lastRefreshAt = Date.now();
      await Promise.all(untrack(readableIds).map(read));
    } finally {
      setChecking(false);
    }
  }

  createEffect(readableIds, (ids) => {
    for (const serverId of ids) if (untrack(() => readings[serverId]) === undefined) void read(serverId);
  });

  onSettled(() => {
    refresh();
    const refreshWhenDue = () => {
      if (Date.now() - lastRefreshAt >= COMPUTER_STATS_REFRESH_MS) refresh();
    };
    const timer = window.setInterval(refreshWhenDue, COMPUTER_STATS_REFRESH_MS);
    document.addEventListener("visibilitychange", refreshWhenDue);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refreshWhenDue);
    };
  });

  const computers = createMemo((): ComputerRow[] =>
    orderComputers(
      servers().map((server) => {
        const thisComputer = isThisComputer(server);
        return {
          server,
          thisComputer,
          platform: thisComputer ? localPlatform() : (server.platform ?? null),
          stats: computerStats(server, computerStatsReadable(server) ? readings[server.id] : undefined),
          block: remoteDesktopBlock(server, remoteDesktopOn()),
        };
      }),
    ),
  );

  async function turnOn(): Promise<void> {
    setTurningOn(true);
    try {
      await advanced.change("remoteDesktop", true);
    } catch (error) {
      actionToast.error(errorMessage(error, t("advanced.saveFailed")));
    } finally {
      setTurningOn(false);
    }
  }

  return (
    <ComputersPageView
      computers={computers()}
      remoteDesktopOn={remoteDesktopOn()}
      canTurnOn={advanced.canChange()}
      turningOn={turningOn()}
      checking={checking()}
      onCheckAgain={() => void checkAgain()}
      opening={remoteDesktopConnectingServerId()}
      frame={headerFrame()}
      onBack={windowPage.closeComputers}
      onOpen={(serverId, trigger) => void openRemoteDesktopWorkspace(serverId, trigger)}
      onTurnOn={() => void turnOn()}
      onUsageHandoff={(serverId, on) =>
        void setServerUsageHandoff(serverId, on).catch((error: unknown) =>
          actionToast.error(errorMessage(error, t("advanced.saveFailed"))),
        )
      }
    />
  );
}
