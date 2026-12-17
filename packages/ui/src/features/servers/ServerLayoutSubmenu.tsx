import type { AppTextKey } from "@codebot/i18n";
import { AppWindow, ChevronRight, ChevronsUpDown, PanelLeft, Rows2 } from "@codebot/ui";
import { For } from "solid-js";
import { useText } from "../../text";
import type { ServerActionMenu } from "./ServerActionItems";
import { ServerMenuCheck } from "./ServerMenuCheck";

export const SERVER_VIEWS = ["rail", "stack", "menu"] as const;
export type ServerView = (typeof SERVER_VIEWS)[number];

const SERVER_VIEW_LABELS = {
  rail: "server.menu.layoutRail",
  stack: "server.menu.layoutStack",
  menu: "server.menu.layoutMenu",
} as const satisfies Record<ServerView, AppTextKey>;

const SERVER_VIEW_ICONS = { rail: PanelLeft, stack: Rows2, menu: ChevronsUpDown } as const satisfies Record<
  ServerView,
  typeof PanelLeft
>;

export interface ServerLayoutChoice {
  view: ServerView;
  onViewChange: (view: ServerView) => void;
}

export function ServerLayoutSubmenu(props: ServerLayoutChoice & { menu: ServerActionMenu }) {
  const { t } = useText();
  const Menu = props.menu;
  return (
    <Menu.Sub>
      <Menu.SubTrigger>
        <AppWindow class="agent-context-icon size-4" aria-hidden="true" />
        <span>{t("server.menu.layout")}</span>
        <span class="ui-menu-trailing">{t(SERVER_VIEW_LABELS[props.view])}</span>
        <ChevronRight class="agent-context-submenu-chevron server-menu-layout-chevron size-4" aria-hidden="true" />
      </Menu.SubTrigger>
      <Menu.Portal>
        <Menu.SubContent class="ui-action-menu agent-context-menu">
          <Menu.RadioGroup
            aria-label={t("server.menu.layout")}
            value={props.view}
            onChange={(value) => {
              const view = SERVER_VIEWS.find((candidate) => candidate === value);
              if (view) props.onViewChange(view);
            }}
          >
            <For each={SERVER_VIEWS}>
              {(view) => {
                const Icon = SERVER_VIEW_ICONS[view];
                return (
                  <Menu.RadioItem value={view}>
                    <ServerMenuCheck checked={props.view === view} />
                    <Icon class="agent-context-icon size-4" aria-hidden="true" />
                    <span>{t(SERVER_VIEW_LABELS[view])}</span>
                  </Menu.RadioItem>
                );
              }}
            </For>
          </Menu.RadioGroup>
        </Menu.SubContent>
      </Menu.Portal>
    </Menu.Sub>
  );
}
