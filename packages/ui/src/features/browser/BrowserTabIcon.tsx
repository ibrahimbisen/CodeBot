import type { BrowserTab, BrowserTabAgent } from "@codebot/contracts/ipc";
import { Globe2, LoaderCircle } from "@codebot/ui";
import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, Show } from "solid-js";
import type { BrowserFullViewProps } from "./browser-full-view-types";
import { browserDisplayUrl } from "./browser-suggestions";
import { type BrowserShortcutName, browserShortcutGlyph } from "./browser-view-shortcuts";

export function BrowserOwnerIcon(props: { agent: BrowserTabAgent | undefined; acting?: boolean }) {
  return (
    <Show when={props.agent} fallback={<Globe2 class="browser-full-owner-globe" aria-hidden="true" />}>
      {(agent) => (
        <AgentAvatar
          agent={agent()}
          class={props.acting ? "browser-full-owner-avatar browser-full-owner-acting" : "browser-full-owner-avatar"}
        />
      )}
    </Show>
  );
}

export function BrowserSiteIcon(props: { icon: string | undefined; acting?: boolean; fallback: JSX.Element }) {
  const [broken, setBroken] = createSignal<string>();
  return (
    <Show when={props.icon !== broken() && props.icon} fallback={props.fallback}>
      {(icon) => (
        <img
          class={props.acting ? "browser-site-icon browser-full-owner-acting" : "browser-site-icon"}
          src={icon()}
          alt=""
          draggable={false}
          onError={() => setBroken(icon())}
        />
      )}
    </Show>
  );
}

export function BrowserTabIcon(props: { view: BrowserFullViewProps; tab: BrowserTab }) {
  const acting = () => props.view.controlForTab(props.tab)?.phase === "acting";
  return (
    <Show when={!props.tab.loading} fallback={<LoaderCircle class="browser-full-spin" aria-hidden="true" />}>
      <BrowserSiteIcon
        icon={props.tab.icon}
        acting={acting()}
        fallback={<BrowserOwnerIcon agent={props.view.ownerForTab(props.tab)} acting={acting()} />}
      />
    </Show>
  );
}

export function BrowserShortcutHint(props: { view: BrowserFullViewProps; name: BrowserShortcutName }) {
  return (
    <Show when={props.view.shortcuts}>
      {(platform) => (
        <span class="ui-menu-trailing" aria-hidden="true">
          {browserShortcutGlyph(props.name, platform())}
        </span>
      )}
    </Show>
  );
}

export function useBrowserTabTitle() {
  const { t } = useText();
  return (tab: BrowserTab) =>
    tab.loading && !tab.title ? t("common.loading") : tab.title || browserDisplayUrl(tab.url) || t("browser.newTab");
}
