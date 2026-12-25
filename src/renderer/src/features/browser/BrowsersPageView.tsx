import type { BrowserTab } from "@codebot/contracts/ipc";
import { Button, Eye, Globe2, IconButton, X } from "@codebot/ui";
import { BrowserSiteIcon } from "@codebot/ui/features/browser/BrowserTabIcon";
import { timeAgo } from "@codebot/ui/features/crm/crm-model";
import { PageHeader, type PageHeaderFrame } from "@codebot/ui/features/window/PageHeader";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, For, Show } from "solid-js";
import { agentBrowserTab } from "./browser-window-model";

export interface BrowsersPageViewProps {
  tabs: readonly BrowserTab[];
  enabled: boolean;
  limit: number | undefined;
  now: number;
  closing: ReadonlySet<string>;
  canTurnOn: boolean;
  turningOn: boolean;
  frame?: PageHeaderFrame | undefined;
  agentName: (tab: BrowserTab) => string | undefined;
  onBack: () => void;
  onView: (tab: BrowserTab) => void;
  onClose: (tabIds: readonly string[]) => void;
  onTurnOn: () => void;
}

function shortAddress(url: string): string {
  try {
    const parsed = new URL(url);
    return `${parsed.host}${parsed.pathname === "/" ? "" : parsed.pathname}`;
  } catch {
    return url;
  }
}

export function BrowsersPageView(props: BrowsersPageViewProps): JSX.Element {
  const { t, locale } = useText();
  const tabs = createMemo(() =>
    [...props.tabs].sort((left, right) => (right.lastUsedAt ?? 0) - (left.lastUsedAt ?? 0)),
  );
  const agentTabs = () => tabs().filter(agentBrowserTab);

  const status = (tab: BrowserTab) => {
    if (tab.sleeping) return t("browser.page.status.sleeping");
    return tab.shown ? t("browser.page.status.visible") : t("browser.page.status.hidden");
  };

  const owner = (tab: BrowserTab) =>
    agentBrowserTab(tab) ? (props.agentName(tab) ?? t("browser.page.unknownAgent")) : t("browser.page.noAgent");

  return (
    <section class="browsers-page" aria-label={t("browser.page.title")}>
      <PageHeader title={t("browser.page.title")} onBack={props.onBack} frame={props.frame}>
        <Show when={props.enabled && agentTabs().length > 0}>
          <Button
            class="browsers-page-close"
            size="sm"
            variant="secondary"
            disabled={props.closing.size > 0}
            onClick={() => props.onClose(agentTabs().map((tab) => tab.id))}
          >
            <span class="browsers-page-close-label">{t("browser.page.closeAll")}</span>
          </Button>
        </Show>
      </PageHeader>
      <div class="browsers-page-body">
        <Show
          when={props.enabled}
          fallback={
            <div class="file-list-message" role="status">
              <Globe2 class="live-pages-message-icon" aria-hidden="true" />
              <p class="file-list-message-title">{t("browser.page.off.title")}</p>
              <p class="file-list-message-description">{t("browser.page.off.description")}</p>
              <Show when={props.canTurnOn}>
                <Button size="sm" loading={props.turningOn} onClick={props.onTurnOn}>
                  {t("browser.page.off.turnOn")}
                </Button>
              </Show>
            </div>
          }
        >
          <p class="browsers-page-summary" role="status">
            <Show when={props.limit} fallback={t("browser.page.summaryNoLimit", { count: agentTabs().length })}>
              {(limit) => t("browser.page.summary", { open: agentTabs().length, limit: limit() })}
            </Show>
          </p>
          <Show
            when={tabs().length > 0}
            fallback={
              <div class="file-list-message" role="status">
                <Globe2 class="live-pages-message-icon" aria-hidden="true" />
                <p class="file-list-message-title">{t("browser.page.empty")}</p>
                <p class="file-list-message-description">{t("browser.page.emptyDetail")}</p>
              </div>
            }
          >
            <ul class="browsers-page-list" aria-label={t("browser.page.title")}>
              <For each={tabs()} keyed={(tab) => tab.id}>
                {(tab) => (
                  <li class="browsers-page-row">
                    <BrowserSiteIcon
                      icon={tab().icon}
                      fallback={<Globe2 class="browsers-page-row-icon" aria-hidden="true" />}
                    />
                    <div class="browsers-page-row-text">
                      <span class="browsers-page-row-title">{tab().title}</span>
                      <span class="browsers-page-row-url">{shortAddress(tab().url)}</span>
                      <span class="browsers-page-row-meta">
                        {[
                          owner(tab()),
                          tab().lastUsedAt === undefined
                            ? null
                            : t("browser.page.lastUsed", {
                                time: timeAgo(locale(), new Date(tab().lastUsedAt ?? 0).toISOString(), props.now),
                              }),
                          status(tab()),
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                    </div>
                    <div class="browsers-page-row-actions">
                      <Show when={props.agentName(tab())}>
                        <IconButton variant="ghost" label={t("browser.page.view")} onClick={() => props.onView(tab())}>
                          <Eye aria-hidden="true" />
                        </IconButton>
                      </Show>
                      <IconButton
                        variant="ghost"
                        label={t("browser.page.close")}
                        disabled={props.closing.has(tab().id)}
                        onClick={() => props.onClose([tab().id])}
                      >
                        <X aria-hidden="true" />
                      </IconButton>
                    </div>
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </Show>
      </div>
    </section>
  );
}
