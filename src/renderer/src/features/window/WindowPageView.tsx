import { useText } from "@codebot/ui/text";
import { Loading, Match, Show, Switch } from "solid-js";
import {
  AgentUsagePanel,
  AllAccountsSection,
  BrowsersPage,
  ComputersPage,
  CrmPage,
  LeftoverSection,
  LibraryPanel,
  LivePagesPage,
  WorkflowsPage,
} from "../../lazy-views";
import { SkillsMarketplace } from "../../WorkspaceOverlays";
import { SchedulePanel } from "../schedule/SchedulePanel";
import { useServers } from "../servers/servers-context";
import { UsageMachine } from "../usage/UsageMachine";
import { useUsage } from "../usage/usage-context";
import { SettingsPage } from "./SettingsPage";
import { type SettingsKind, useWindowPage } from "./window-page-context";

export function WindowPageView() {
  const { t } = useText();
  const windowPage = useWindowPage();
  const usage = useUsage();
  const { servers } = useServers();
  const settingsKind = (): SettingsKind | null => {
    const page = windowPage.page();
    if (page === "settings") return "personal";
    return page === "server-settings" ? "server" : null;
  };
  const hostName = (serverId: string) =>
    servers().find((server) => server.id === serverId)?.name ?? t("app.page.serverFallback");
  const livePages = () => windowPage.page() === "livePages";
  const browsers = () => windowPage.page() === "browsers";
  const computers = () => windowPage.page() === "computers";
  const velm = () => windowPage.page() === "velm";
  return (
    <Show
      when={windowPage.page() !== "pricing"}
      fallback={<div class="window-page-portal" ref={windowPage.setPricingMount} />}
    >
      <Show
        when={settingsKind() || livePages() || browsers() || computers() || velm() ? null : usage.state.serverId}
        fallback={
          <Show
            when={settingsKind()}
            keyed
            fallback={
              <Switch fallback={<SkillsMarketplace />}>
                <Match when={livePages()}>
                  <Loading>
                    <LivePagesPage />
                  </Loading>
                </Match>
                <Match when={browsers()}>
                  <Loading>
                    <BrowsersPage />
                  </Loading>
                </Match>
                <Match when={computers()}>
                  <Loading>
                    <ComputersPage />
                  </Loading>
                </Match>
                <Match when={velm()}>{null}</Match>
              </Switch>
            }
          >
            {(kind) => <SettingsPage kind={kind} />}
          </Show>
        }
      >
        {(serverId) => (
          <Switch
            fallback={
              <Loading>
                <AgentUsagePanel
                  serverId={serverId()}
                  hostName={hostName(serverId())}
                  agentId={usage.state.agentId}
                  onBack={usage.closeUsage}
                  machine={<UsageMachine serverId={serverId()} />}
                  leftover={
                    <Show when={usage.state.agentId === undefined}>
                      <Loading>
                        <AllAccountsSection />
                      </Loading>
                      <Loading>
                        <LeftoverSection serverId={serverId()} />
                      </Loading>
                    </Show>
                  }
                />
              </Loading>
            }
          >
            <Match when={usage.state.view === "schedule"}>
              <SchedulePanel serverId={serverId()} hostName={hostName(serverId())} onBack={usage.closeUsage} />
            </Match>
            <Match when={usage.state.view === "workflows"}>
              <Loading>
                <WorkflowsPage serverId={serverId()} />
              </Loading>
            </Match>
            <Match when={usage.state.view === "library"}>
              <Loading>
                <LibraryPanel serverId={serverId()} />
              </Loading>
            </Match>
            <Match when={usage.state.view === "crm"}>
              <Loading>
                <CrmPage serverId={serverId()} />
              </Loading>
            </Match>
          </Switch>
        )}
      </Show>
    </Show>
  );
}
