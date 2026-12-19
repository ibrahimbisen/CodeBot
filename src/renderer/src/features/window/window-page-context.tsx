import type { SettingsPageBack, SettingsPagePlacement } from "@codebot/ui/features/settings/SettingsDialogShell";
import { createEffect, createMemo, createSignal, untrack } from "solid-js";
import { createSimpleContext } from "../../simple-context";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";
import { useSettings } from "../settings/settings-context";
import { useUsage } from "../usage/usage-context";

export type WindowPage =
  | "agents"
  | "tasks"
  | "schedule"
  | "workflows"
  | "usage"
  | "library"
  | "livePages"
  | "browsers"
  | "computers"
  | "velm"
  | "crm"
  | "marketplace"
  | "settings"
  | "server-settings"
  | "pricing";

type LocalPage = "livePages" | "browsers" | "computers" | "velm";

export type WindowPageKind = "agents" | "settings" | "titled";

export function windowPageKind(page: WindowPage): WindowPageKind {
  if (page === "settings" || page === "server-settings") return "settings";
  return page === "agents" || page === "tasks" ? "agents" : "titled";
}

interface PricingPagePlacement {
  mount: () => HTMLElement | undefined;
  open: (leave: () => void) => void;
  close: () => void;
}

/** Steps inside a local page (for example a folder in Live Pages) that back and forward walk through. */
export interface LocalPageNav {
  back: SettingsPageBack | null;
  forward: SettingsPageBack | null;
}

export type SettingsKind = "personal" | "server";

const context = createSimpleContext({
  name: "WindowPageProvider",
  init: () => {
    const settings = useSettings();
    const serverSettings = useServerSettings();
    const usage = useUsage();
    const { activeServerId } = useServers();
    const [settingsMounts, setSettingsMounts] = createSignal<SettingsPagePlacement | undefined>();
    const [serverSettingsQuery, setServerSettingsQuery] = createSignal("");
    const [openFirstServerSectionRequest, setOpenFirstServerSectionRequest] = createSignal(0);

    const [localPage, setLocalPage] = createSignal<LocalPage | null>(null);
    let localPageTrigger: HTMLElement | null = null;
    const closeLocalPage = () => setLocalPage(null);

    const [pricingLeave, setPricingLeave] = createSignal<(() => void) | null>(null);
    const [pricingMount, setPricingMount] = createSignal<HTMLElement | undefined>();
    function leavePricing() {
      const leave = untrack(pricingLeave);
      if (!leave) return;
      setPricingLeave(null);
      setPricingMount(undefined);
      leave();
    }
    const pricing: PricingPagePlacement = {
      mount: pricingMount,
      open: (leave) => {
        setPricingLeave(() => leave);
      },
      close: () => {
        setPricingLeave(null);
        setPricingMount(undefined);
      },
    };

    const basePage = createMemo<WindowPage>(() => {
      if (serverSettings.serverSettingsOpen()) return "server-settings";
      if (settings.appSettingsOpen()) return "settings";
      if (settings.skillsMarketplaceOpen()) return "marketplace";
      const local = localPage();
      if (local) return local;
      return usage.state.serverId ? usage.state.view : "agents";
    });
    const page = createMemo<WindowPage>(() => {
      if (pricingLeave()) return "pricing";
      return basePage();
    });

    createEffect(basePage, (_next, previous) => {
      if (previous !== undefined) leavePricing();
    });

    createEffect(settings.appSettingsOpenRequest, (request, previous) => {
      if (previous === undefined || request === previous) return;
      leavePricing();
      closeLocalPage();
      usage.dismissUsage();
      if (untrack(settings.skillsMarketplaceOpen)) settings.setSkillsMarketplaceOpen(false);
      if (untrack(serverSettings.serverSettingsOpen)) serverSettings.setServerSettingsOpen(false);
    });

    createEffect(serverSettings.serverSettingsOpenRequest, (request, previous) => {
      if (previous === undefined || request === previous) return;
      leavePricing();
      closeLocalPage();
      usage.dismissUsage();
      if (untrack(settings.skillsMarketplaceOpen)) settings.setSkillsMarketplaceOpen(false);
      if (untrack(settings.appSettingsOpen)) settings.setAppSettingsOpen(false);
    });

    createEffect(
      () => usage.state.serverId,
      (serverId) => {
        if (!serverId) return;
        closeLocalPage();
        if (untrack(settings.appSettingsOpen)) settings.setAppSettingsOpen(false);
        if (untrack(serverSettings.serverSettingsOpen)) serverSettings.setServerSettingsOpen(false);
        if (untrack(settings.skillsMarketplaceOpen)) settings.setSkillsMarketplaceOpen(false);
      },
    );

    createEffect(settings.skillsMarketplaceOpen, (open) => {
      if (!open) return;
      closeLocalPage();
      usage.dismissUsage();
      if (untrack(settings.appSettingsOpen)) settings.setAppSettingsOpen(false);
      if (untrack(serverSettings.serverSettingsOpen)) serverSettings.setServerSettingsOpen(false);
    });

    createEffect(activeServerId, (serverId, previous) => {
      if (previous === undefined || serverId === previous || !serverId) return;
      if (untrack(serverSettings.serverSettingsOpen)) untrack(() => serverSettings.openServerSettings(serverId, null));
    });

    function openLocalPage(page: LocalPage, source: HTMLElement | null): void {
      leavePricing();
      localPageTrigger = source;
      settings.setAppSettingsOpen(false);
      serverSettings.setServerSettingsOpen(false);
      settings.setSkillsMarketplaceOpen(false);
      usage.dismissUsage();
      setLocalPage(page);
    }

    function leaveLocalPage(): void {
      closeLocalPage();
      queueMicrotask(() => {
        if (localPageTrigger?.isConnected) localPageTrigger.focus({ preventScroll: true });
      });
    }

    const [personalBack, setPersonalBack] = createSignal<SettingsPageBack | null>(null);
    const [serverBack, setServerBack] = createSignal<SettingsPageBack | null>(null);
    const placementFor = (kind: SettingsKind) =>
      createMemo<SettingsPagePlacement | undefined>(() => {
        const mounts = settingsMounts();
        if (!mounts || page() !== (kind === "personal" ? "settings" : "server-settings")) return undefined;
        return { ...mounts, onBack: (back) => (kind === "personal" ? setPersonalBack(back) : setServerBack(back)) };
      });
    const placements = { personal: placementFor("personal"), server: placementFor("server") };

    function settingsPlacement(kind: SettingsKind): SettingsPagePlacement | undefined {
      return placements[kind]();
    }

    const [localNav, setLocalNav] = createSignal<LocalPageNav | null>(null);
    const localNavPage = () => {
      const current = page();
      return current === "livePages" || current === "browsers" || current === "computers" || current === "velm";
    };

    function pageBack(): SettingsPageBack | null {
      if (page() === "settings") return personalBack();
      if (page() === "server-settings") return serverBack();
      return localNavPage() ? (localNav()?.back ?? null) : null;
    }

    function pageForward(): SettingsPageBack | null {
      return localNavPage() ? (localNav()?.forward ?? null) : null;
    }

    return {
      page,
      conversationCovered: () => page() !== "agents",
      setSettingsMounts,
      settingsPlacement,
      serverSettingsQuery,
      setServerSettingsQuery: (query: string) => setServerSettingsQuery(query),
      openFirstServerSectionRequest,
      openFirstServerSection: () => setOpenFirstServerSectionRequest((request) => request + 1),
      pageBack,
      pageForward,
      setLocalNav: (nav: LocalPageNav | null) => setLocalNav(nav),
      pricing,
      setPricingMount: (element: HTMLElement | undefined) => setPricingMount(element),
      leavePricing,
      showAgents() {
        leavePricing();
        settings.setAppSettingsOpen(false);
        serverSettings.setServerSettingsOpen(false);
        settings.setSkillsMarketplaceOpen(false);
        closeLocalPage();
        usage.dismissUsage();
      },
      openTasks(source: HTMLElement | null) {
        leavePricing();
        const serverId = activeServerId();
        if (serverId) usage.openTasks(serverId, source);
      },
      openSchedule(source: HTMLElement | null) {
        leavePricing();
        const serverId = activeServerId();
        if (serverId) usage.openSchedule(serverId, source);
      },
      openWorkflows(source: HTMLElement | null, workflow?: { serverId: string; workflowId: string }) {
        leavePricing();
        const serverId = workflow?.serverId ?? activeServerId();
        if (serverId) usage.openWorkflows(serverId, source, workflow?.workflowId);
      },
      openUsage(source: HTMLElement | null) {
        leavePricing();
        const serverId = activeServerId();
        if (serverId) usage.openUsage(serverId, source);
      },
      openLibrary(source: HTMLElement | null) {
        leavePricing();
        const serverId = activeServerId();
        if (serverId) usage.openLibrary(serverId, source);
      },
      openLivePages(source: HTMLElement | null) {
        openLocalPage("livePages", source);
      },
      closeLivePages() {
        leaveLocalPage();
      },
      openBrowsers(source: HTMLElement | null) {
        openLocalPage("browsers", source);
      },
      closeBrowsers() {
        leaveLocalPage();
      },
      openComputers(source: HTMLElement | null) {
        openLocalPage("computers", source);
      },
      closeComputers() {
        leaveLocalPage();
      },
      openVelm(source: HTMLElement | null) {
        openLocalPage("velm", source);
      },
      closeVelm() {
        leaveLocalPage();
      },
      openCrm(source: HTMLElement | null, connectors = false) {
        leavePricing();
        const serverId = activeServerId();
        if (serverId) usage.openCrm(serverId, source, connectors);
      },
      openSettings(source: HTMLElement | null) {
        leavePricing();
        settings.openAppSettings(source);
      },
    };
  },
});

export const WindowPageProvider = context.provider;
export const useWindowPage = context.use;
