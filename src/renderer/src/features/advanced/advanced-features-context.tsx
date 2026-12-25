import type {
  AdvancedFeatureId,
  AdvancedFeatureSettings,
  HostBrowserSwitch,
  HostBrowserTabLimit,
  ServerSummary,
} from "@codebot/contracts/ipc";
import { ADVANCED_FEATURES_CAPABILITY } from "@codebot/contracts/team-protocol/advanced-features-v1";
import { BROWSER_SWITCH_CAPABILITY } from "@codebot/contracts/team-protocol/browser-switch-v1";
import { BROWSER_TAB_LIMIT_CAPABILITY } from "@codebot/contracts/team-protocol/browser-tab-limit-v1";
import { createMemo, type ParentProps } from "solid-js";
import { createSimpleContext } from "../../simple-context";
import { serverCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { FeatureSwitchesProvider } from "./feature-switches-context";
import { hostSwitch } from "./host-switch";

type SwitchCapability =
  | typeof ADVANCED_FEATURES_CAPABILITY
  | typeof BROWSER_SWITCH_CAPABILITY
  | typeof BROWSER_TAB_LIMIT_CAPABILITY;

function readable(server: ServerSummary | undefined, capability: SwitchCapability): server is ServerSummary {
  if (!server) return false;
  if (server.kind === "local") return true;
  return server.state === "online" && serverSupportsCapability(server, capability);
}

function hostBrowserSettings(server: () => ServerSummary | undefined) {
  const keyFor = (capability: SwitchCapability) =>
    createMemo(() => {
      const current = server();
      return readable(current, capability) ? current.id : undefined;
    });
  const browser = hostSwitch<HostBrowserSwitch, boolean>(
    keyFor(BROWSER_SWITCH_CAPABILITY),
    (serverId) => window.codebot.hostAdmin.getBrowserSwitch(serverId),
    (enabled, serverId) => window.codebot.hostAdmin.setBrowserSwitch(enabled, serverId),
  );
  const tabLimit = hostSwitch<HostBrowserTabLimit, number>(
    keyFor(BROWSER_TAB_LIMIT_CAPABILITY),
    (serverId) => window.codebot.hostAdmin.getBrowserTabLimit(serverId),
    (limit, serverId) => window.codebot.hostAdmin.setBrowserTabLimit(limit, serverId),
  );
  return {
    browserReadable: (): boolean => browser.value() !== undefined,
    browserEnabled: (): boolean => browser.value()?.enabled !== false,
    browserCanChange: (): boolean =>
      browser.value() !== undefined && serverCanAdminister(server(), BROWSER_SWITCH_CAPABILITY),
    changeBrowser: browser.change,
    browserTabLimit: (): number | undefined => tabLimit.value()?.limit,
    browserTabLimitCanChange: (): boolean =>
      tabLimit.value() !== undefined && serverCanAdminister(server(), BROWSER_TAB_LIMIT_CAPABILITY),
    changeBrowserTabLimit: tabLimit.change,
  };
}

export type HostBrowserSettings = ReturnType<typeof hostBrowserSettings>;

const context = createSimpleContext({
  name: "AdvancedFeatures",
  init: () => {
    const { activeServer, servers } = useServers();
    const readKey = createMemo(() => {
      const server = activeServer();
      return readable(server, ADVANCED_FEATURES_CAPABILITY) ? server.id : undefined;
    });
    const thisComputer = hostBrowserSettings(() => servers().find((server) => server.kind === "local"));
    const joined = hostBrowserSettings(() => {
      const server = activeServer();
      return server?.kind === "local" ? undefined : server;
    });
    const active = (): HostBrowserSettings => (activeServer()?.kind === "local" ? thisComputer : joined);
    const features = hostSwitch<AdvancedFeatureSettings, { feature: AdvancedFeatureId; enabled: boolean }>(
      readKey,
      (serverId) => window.codebot.hostAdmin.getAdvancedFeatures(serverId),
      (change, serverId) => window.codebot.hostAdmin.setAdvancedFeature(change, serverId),
    );
    return {
      settings: features.value,
      loadFailed: features.failed,
      enabled: (feature: AdvancedFeatureId): boolean => features.value()?.[feature] === true,
      canChange: (): boolean => {
        const server = activeServer();
        return readKey() !== undefined && serverCanAdminister(server, ADVANCED_FEATURES_CAPABILITY);
      },
      thisComputer,
      browserReadable: (): boolean => active().browserReadable(),
      browserEnabled: (): boolean => active().browserEnabled(),
      browserCanChange: (): boolean => active().browserCanChange(),
      changeBrowser: (enabled: boolean): Promise<void> => active().changeBrowser(enabled),
      browserTabLimit: (): number | undefined => active().browserTabLimit(),
      browserTabLimitCanChange: (): boolean => active().browserTabLimitCanChange(),
      changeBrowserTabLimit: (limit: number): Promise<void> => active().changeBrowserTabLimit(limit),
      change: (feature: AdvancedFeatureId, enabled: boolean): Promise<void> => features.change({ feature, enabled }),
    };
  },
});

export const useAdvancedFeatures = context.use;

function ActiveFeatureSwitches(props: ParentProps) {
  const { enabled } = useAdvancedFeatures();
  return <FeatureSwitchesProvider enabled={enabled}>{props.children}</FeatureSwitchesProvider>;
}

export function AdvancedFeaturesProvider(props: ParentProps) {
  return (
    <context.provider>
      <ActiveFeatureSwitches>{props.children}</ActiveFeatureSwitches>
    </context.provider>
  );
}
