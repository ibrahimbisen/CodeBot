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
import { createEffect, createMemo, createSignal } from "solid-js";
import { createSimpleContext } from "../../simple-context";
import { serverCanAdminister, serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";

type SwitchCapability =
  | typeof ADVANCED_FEATURES_CAPABILITY
  | typeof BROWSER_SWITCH_CAPABILITY
  | typeof BROWSER_TAB_LIMIT_CAPABILITY;

const FIRST_RETRY_MS = 3_000;
const LAST_RETRY_MS = 60_000;

function readUntilDone<T>(read: () => Promise<T>, done: (value: T) => void, failed?: () => void): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let ended = false;
  const attempt = (delayMs: number): void => {
    read().then(
      (value) => {
        if (!ended) done(value);
      },
      () => {
        if (ended) return;
        failed?.();
        timer = setTimeout(() => attempt(Math.min(delayMs * 2, LAST_RETRY_MS)), delayMs);
      },
    );
  };
  attempt(FIRST_RETRY_MS);
  return () => {
    ended = true;
    clearTimeout(timer);
  };
}

function readable(server: ServerSummary | undefined, capability: SwitchCapability): server is ServerSummary {
  if (!server) return false;
  if (server.kind === "local") return true;
  return server.state === "online" && serverSupportsCapability(server, capability);
}

function hostBrowserSettings(server: () => ServerSummary | undefined) {
  const [browser, setBrowser] = createSignal<HostBrowserSwitch | undefined>(undefined);
  const browserKey = createMemo(() => {
    const current = server();
    return readable(current, BROWSER_SWITCH_CAPABILITY) ? current.id : undefined;
  });
  createEffect(browserKey, (serverId) => {
    setBrowser(undefined);
    if (serverId === undefined) return;
    return readUntilDone(() => window.codebot.hostAdmin.getBrowserSwitch(serverId), setBrowser);
  });
  const [tabLimit, setTabLimit] = createSignal<HostBrowserTabLimit | undefined>(undefined);
  const tabLimitKey = createMemo(() => {
    const current = server();
    return readable(current, BROWSER_TAB_LIMIT_CAPABILITY) ? current.id : undefined;
  });
  createEffect(tabLimitKey, (serverId) => {
    setTabLimit(undefined);
    if (serverId === undefined) return;
    return readUntilDone(() => window.codebot.hostAdmin.getBrowserTabLimit(serverId), setTabLimit);
  });
  return {
    browserReadable: (): boolean => browser() !== undefined,
    browserEnabled: (): boolean => browser()?.enabled !== false,
    browserCanChange: (): boolean =>
      browser() !== undefined && serverCanAdminister(server(), BROWSER_SWITCH_CAPABILITY),
    async changeBrowser(enabled: boolean): Promise<void> {
      const serverId = browserKey();
      if (serverId === undefined) return;
      const next = await window.codebot.hostAdmin.setBrowserSwitch(enabled, serverId);
      if (browserKey() === serverId) setBrowser(next);
    },
    browserTabLimit: (): number | undefined => tabLimit()?.limit,
    browserTabLimitCanChange: (): boolean =>
      tabLimit() !== undefined && serverCanAdminister(server(), BROWSER_TAB_LIMIT_CAPABILITY),
    async changeBrowserTabLimit(limit: number): Promise<void> {
      const serverId = tabLimitKey();
      if (serverId === undefined) return;
      const next = await window.codebot.hostAdmin.setBrowserTabLimit(limit, serverId);
      if (tabLimitKey() === serverId) setTabLimit(next);
    },
  };
}

export type HostBrowserSettings = ReturnType<typeof hostBrowserSettings>;

const context = createSimpleContext({
  name: "AdvancedFeatures",
  init: () => {
    const { activeServer, servers } = useServers();
    const [settings, setSettings] = createSignal<AdvancedFeatureSettings | undefined>(undefined);
    const [loadFailed, setLoadFailed] = createSignal(false);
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
    createEffect(readKey, (serverId) => {
      setSettings(undefined);
      setLoadFailed(false);
      if (serverId === undefined) return;
      return readUntilDone(
        () => window.codebot.hostAdmin.getAdvancedFeatures(serverId),
        (next) => {
          setLoadFailed(false);
          setSettings(next);
        },
        () => setLoadFailed(true),
      );
    });
    return {
      settings,
      loadFailed,
      enabled: (feature: AdvancedFeatureId): boolean => settings()?.[feature] === true,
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
      async change(feature: AdvancedFeatureId, enabled: boolean): Promise<void> {
        const serverId = readKey();
        if (serverId === undefined) return;
        const next = await window.codebot.hostAdmin.setAdvancedFeature({ feature, enabled }, serverId);
        if (readKey() === serverId) setSettings(next);
      },
    };
  },
});

export const AdvancedFeaturesProvider = context.provider;
export const useAdvancedFeatures = context.use;
