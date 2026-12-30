import type { BrowserTab } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, onSettled } from "solid-js";
import { actionToast } from "../../action-toast";
import { useNavigation } from "../../navigation";
import { pollWhileVisible } from "../../poll-while-visible";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { useAgents } from "../agents/agents-context";
import { useConversationController } from "../conversation/conversation-controller-context";
import { useServers } from "../servers/servers-context";
import { createPageHeaderFrame } from "../window/page-header-frame";
import { useWindowPage } from "../window/window-page-context";
import { BrowsersPageView } from "./BrowsersPageView";
import { useBrowserTabs } from "./browser-context";
import { browserPort } from "./browser-port";
import { ownsBrowserTab } from "./browser-window-model";

const REFRESH_MS = 15_000;

export function BrowsersPage(): JSX.Element {
  const { t, errorMessage } = useText();
  const windowPage = useWindowPage();
  const advanced = useAdvancedFeatures();
  const browserTabs = useBrowserTabs();
  const { activeServer } = useServers();
  const { agentList } = useAgents();
  const { selectAgent } = useNavigation();
  const { setBrowserTakeoverPageRequest } = useConversationController();
  const headerFrame = createPageHeaderFrame();
  const [now, setNow] = createSignal(Date.now());
  const [closing, setClosing] = createSignal<ReadonlySet<string>>(new Set());
  const [turningOn, setTurningOn] = createSignal(false);

  const supported = () => browserTabs.supportsBrowser(activeServer());
  const ownerOf = (tab: BrowserTab) => agentList().find((agent) => ownsBrowserTab(agent, tab));

  function refresh(): void {
    setNow(Date.now());
    if (!supported()) return;
    const load = browserTabs.beginBrowserLoad();
    browserTabs.loadDisplayState(activeServer()).then(load, () => undefined);
  }

  onSettled(() => {
    refresh();
    return pollWhileVisible(refresh, REFRESH_MS);
  });

  async function close(tabIds: readonly string[]): Promise<void> {
    setClosing((current) => new Set([...current, ...tabIds]));
    try {
      const results = await Promise.allSettled(tabIds.map((tabId) => browserPort().browser.close(tabId)));
      const failed = results.find((result): result is PromiseRejectedResult => result.status === "rejected");
      if (failed) actionToast.error(errorMessage(failed.reason, t("browser.page.closeFailed")));
    } finally {
      setClosing((current) => new Set([...current].filter((tabId) => !tabIds.includes(tabId))));
      refresh();
    }
  }

  function view(tab: BrowserTab): void {
    const owner = ownerOf(tab);
    if (!owner) return;
    windowPage.showAgents();
    if (selectAgent(owner.id)) setBrowserTakeoverPageRequest({ agentId: owner.id, tabId: tab.id });
  }

  async function turnOn(): Promise<void> {
    setTurningOn(true);
    try {
      await advanced.changeBrowser(true);
    } catch (error) {
      actionToast.error(errorMessage(error, t("advanced.saveFailed")));
    } finally {
      setTurningOn(false);
    }
  }

  return (
    <BrowsersPageView
      tabs={browserTabs.browserTabs()}
      enabled={advanced.browserEnabled()}
      limit={advanced.browserTabLimit()}
      now={now()}
      closing={closing()}
      canTurnOn={advanced.browserCanChange()}
      turningOn={turningOn()}
      frame={headerFrame()}
      agentName={(tab) => ownerOf(tab)?.name}
      onBack={windowPage.closeBrowsers}
      onView={view}
      onClose={(tabIds) => void close(tabIds)}
      onTurnOn={() => void turnOn()}
    />
  );
}
