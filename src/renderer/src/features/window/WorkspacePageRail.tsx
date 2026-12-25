import { agentProviderName, isUpdateActivePhase } from "@codebot/contracts/ipc";
import { AGENT_TASKS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-tasks-v1";
import { CRM_CAPABILITY } from "@codebot/contracts/team-protocol/crm-v1";
import { PROVIDER_ACCOUNTS_CAPABILITY } from "@codebot/contracts/team-protocol/provider-accounts-v1";
import { LogIn, Plus, toast } from "@codebot/ui";
import { type AccountUsageProviderRow, accountUsageCardRows } from "@codebot/ui/features/account/account-usage-view";
import { ServerMenu } from "@codebot/ui/features/servers/ServerMenu";
import { ServerRail, serverStackRows } from "@codebot/ui/features/servers/ServerRail";
import { PageRail, type PageRailPage, type RailMenuItem } from "@codebot/ui/features/window/PageRail";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";
import { appPort } from "../../app-port";
import { useLayout } from "../../layout";
import { ComputersPage, LivePagesPage, VelmPage, WorkflowsPage } from "../../lazy-views";
import { usePlatform } from "../../platform";
import { useProviders } from "../../providers";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgents } from "../agents/agents-context";
import { useBrowserTabs } from "../browser/browser-context";
import { agentBrowserTab } from "../browser/browser-window-model";
import { useCustomAgents } from "../custom-agents/custom-agents-context";
import { serverHasStorage } from "../files/storage-usage";
import { useServerActions } from "../servers/server-actions";
import {
  activeServerHasProviderSettings,
  serverCanAdminister,
  serverSupportsCapability,
} from "../servers/server-capabilities";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { useSettings } from "../settings/settings-context";
import { useUpdates } from "../updates/updates-context";
import { useWhatsNew } from "../updates/whats-new-context";
import { createComputersUsage } from "../usage/computers-usage";
import { usePlanLimitRows } from "../usage/plan-limit-rows";
import { createSwitchAccount } from "../usage/switch-account";
import { signInUsageRow, withAccountSignIn } from "../usage/usage-account-sign-in";
import { useUsage } from "../usage/usage-context";
import { usageMenuSignIns } from "../usage/usage-menu-sign-ins";
import { useVelmActions } from "../velm/velm-actions";
import { createWorkflowMediaCredits } from "../workflows/workflow-media-credits";
import { desktopMediaCredits } from "../workflows/workflows-port";
import { RailHelpMenu } from "./RailHelpMenu";
import { useWindowPage } from "./window-page-context";

export function WorkspacePageRail(props: { hidden: boolean; projects?: boolean }) {
  const text = useText();
  const windowPage = useWindowPage();
  const advanced = useAdvancedFeatures();
  const { openAppSettings, setSkillsMarketplaceOpen, setPendingPluginSlug, setPendingPluginConnect } = useSettings();
  const usage = useUsage();
  const updates = useUpdates();
  const layout = useLayout();
  const whatsNew = useWhatsNew();
  const { activeServer } = useServers();
  const platform = usePlatform();
  const serverActions = useServerActions();
  const { openServerSettings, serverSettingsTarget, serverSettingsShownSection } = useServerSettings();
  const logo = () => {
    const info = platform.appInfo();
    return info && info.platform !== "darwin" ? { variant: info.variant } : undefined;
  };
  const usageRows = usePlanLimitRows();
  const computersUsage = createComputersUsage();
  // A member who may not see the accounts of a server keeps the rows of the rings.
  const usageAccounts = () =>
    serverCanAdminister(activeServer(), PROVIDER_ACCOUNTS_CAPABILITY)
      ? withAccountSignIn(
          accountUsageCardRows(usageRows(), agentStatus().providers, text),
          providers.providerAccounts(),
        )
      : undefined;
  const mediaCredits = createWorkflowMediaCredits(
    () => (windowPage.page() === "workflows" ? usage.state.serverId : null),
    desktopMediaCredits,
  );
  const { customAgentUsage } = useCustomAgents();
  const localAgentUsage = () => (activeServer()?.kind === "local" ? customAgentUsage() : []);
  const updateNotice = () => {
    const phase = updates.status().phase;
    if (!layout.leftPanelCompact() || !isUpdateActivePhase(phase)) return undefined;
    return text.t(phase === "ready" || phase === "installing" ? "account.update.ready" : "account.update.available");
  };
  const tasksAvailable = () => {
    const server = activeServer();
    return !server || server.kind === "local" || serverSupportsCapability(server, AGENT_TASKS_CAPABILITY);
  };
  const openProviders = () => {
    const server = activeServer();
    if (!server || !activeServerHasProviderSettings(server)) return undefined;
    return (button: HTMLElement) => openServerSettings(server.id, button, "providers");
  };
  const { agentStatus, agentList } = useAgents();
  const velm = useVelmActions();
  const browserTabs = useBrowserTabs();
  const browsersAvailable = () => browserTabs.supportsBrowser(activeServer()) && platform.chatWindow === null;
  const providers = useProviders();
  const signInFromUsage = (row: AccountUsageProviderRow) =>
    void signInUsageRow(row, {
      connectProvider: providers.connectProvider,
      accounts: providers.providerAccounts(),
      showHostSignIn: (provider) => {
        const server = activeServer();
        if (server) openServerSettings(server.id, null, "providers", provider);
      },
    }).catch((error: unknown) =>
      toast.error(text.errorMessage(error, text.t("provider.account.actionFailed", { name: row.name }))),
    );
  const switchAccount = createSwitchAccount(async (input, computerId) => {
    if (computerId !== undefined) return computersUsage.useAccount(computerId, input);
    await providers.providerAccounts()?.use?.(input.provider, input.accountId, input.acceptCost);
    return agentStatus().providers?.find((row) => row.id === input.provider)?.accountUse;
  });
  const usageMenu = (row: AccountUsageProviderRow): RailMenuItem[] => {
    const signIns = usageMenuSignIns({
      row,
      rows: usageRows(),
      providers: agentStatus().providers ?? [],
      agentProviders: agentList().map((agent) => agent.provider),
      canConnect: (provider) => providers.connection.connectKind(provider) !== null,
    }).map(
      (provider): RailMenuItem => ({
        label: text.t("app.rail.signIn", { name: provider.displayName ?? agentProviderName(provider.id) }),
        icon: LogIn,
        open: () => void providers.connection.connect(provider.id),
      }),
    );
    const open = openProviders();
    return [...signIns, ...(open ? [{ label: text.t("app.rail.addProvider"), icon: Plus, open }] : [])];
  };
  const crmShown = () => serverCanAdminister(activeServer(), CRM_CAPABILITY) && usage.crmEnabled() === true;
  function crmRailAction(): ((button: HTMLElement) => void) | undefined {
    return crmShown() ? windowPage.openCrm : undefined;
  }
  function crmConnectorsAction(): ((button: HTMLElement) => void) | undefined {
    if (!crmShown()) return undefined;
    return (button) => windowPage.openCrm(button, true);
  }
  const serversStacked = () => platform.appInfo() !== null && layout.serverView() === "stack";
  const current = (): PageRailPage | null => {
    const page = windowPage.page();
    if (page === "agents") return "agents";
    if (page === "server-settings") {
      const providers =
        serverSettingsShownSection() === "providers" && serverSettingsTarget()?.id === activeServer()?.id;
      return providers ? "providers" : null;
    }
    return page === "pricing" ? null : page;
  };
  const rail = (
    <PageRail
      hidden={props.hidden}
      current={current()}
      pinned={layout.railPinned()}
      onPinChange={layout.setRailPinned}
      usageRows={usageRows()}
      usageAccounts={usageAccounts()}
      usageMenu={usageMenu}
      onUsageSignIn={signInFromUsage}
      onUsageUse={switchAccount.choose}
      computersUsage={computersUsage.usage()}
      onUsageCardOpen={computersUsage.opened}
      customAgentUsage={localAgentUsage()}
      mediaCredits={mediaCredits()}
      onMediaCredits={(provider) => {
        windowPage.leavePricing();
        setPendingPluginConnect(false);
        setPendingPluginSlug(provider);
        setSkillsMarketplaceOpen(true);
      }}
      agentsLabel={props.projects ? text.t("project.rail.projects") : undefined}
      onAgents={() => windowPage.showAgents()}
      onWorkflows={() => windowPage.openWorkflows(null)}
      onPreloadWorkflows={() => void WorkflowsPage.preload()}
      onSchedule={advanced.enabled("routines") ? windowPage.openSchedule : undefined}
      onTasks={tasksAvailable() ? windowPage.openTasks : undefined}
      onUsage={windowPage.openUsage}
      onLibrary={serverHasStorage(activeServer()) ? windowPage.openLibrary : undefined}
      onLivePages={platform.chatWindow === null ? windowPage.openLivePages : undefined}
      onPreloadLivePages={() => void LivePagesPage.preload()}
      onBrowsers={browsersAvailable() ? windowPage.openBrowsers : undefined}
      browserTabCount={advanced.browserEnabled() ? browserTabs.browserTabs().filter(agentBrowserTab).length : 0}
      onComputers={platform.chatWindow === null ? windowPage.openComputers : undefined}
      onPreloadComputers={() => void ComputersPage.preload()}
      onVelm={velm.available() ? velm.open : undefined}
      onPreloadVelm={() => void VelmPage.preload()}
      onProviders={openProviders()}
      onCrm={crmRailAction()}
      onCrmConnectors={crmConnectorsAction()}
      hiddenItems={layout.railHidden()}
      onHiddenChange={layout.setRailHidden}
      onMarketplace={
        advanced.enabled("marketplace")
          ? () => {
              windowPage.leavePricing();
              setSkillsMarketplaceOpen(true);
            }
          : undefined
      }
      onSettings={(button) => (updateNotice() ? openAppSettings(button, "updates") : windowPage.openSettings(button))}
      settingsNotice={updateNotice()}
      logo={logo()}
      serverStackRows={
        serversStacked()
          ? serverStackRows({
              servers: serverActions.orderedServers(),
              hiddenServers: serverActions.hiddenServers(),
            })
          : undefined
      }
      server={
        <Show when={platform.appInfo()}>
          <Show
            when={serversStacked()}
            fallback={
              <ServerMenu
                rail
                serverName={activeServer()?.name ?? text.t("sidebar.topbar.localServer")}
                servers={serverActions.orderedServers()}
                view={layout.serverView()}
                onViewChange={layout.setServerView}
                onSelect={serverActions.select}
                onAdd={serverActions.add}
                addCreatesServer={serverActions.addCreatesServer()}
                hiddenServers={serverActions.hiddenServers()}
                {...serverActions.callbacks}
              />
            }
          >
            <ServerRail
              stacked={{ view: layout.serverView(), onViewChange: layout.setServerView }}
              servers={serverActions.orderedServers()}
              onSelect={serverActions.select}
              onOpenChat={serverActions.openServerChat}
              onReorder={serverActions.reorder}
              onAdd={serverActions.add}
              addCreatesServer={serverActions.addCreatesServer()}
              hiddenServers={serverActions.hiddenServers()}
              {...serverActions.callbacks}
            />
          </Show>
        </Show>
      }
      help={
        <RailHelpMenu
          version={whatsNew.state.current}
          onOpenWhatsNew={whatsNew.reopen}
          onOpenLink={(destination) => void appPort().openExternal(destination)}
          onOpenUrl={appPort().openUrl}
        />
      }
    />
  );
  return (
    <>
      {rail}
      {switchAccount.dialog()}
    </>
  );
}
