import { SIDEBAR_UNASSIGNED_SECTION_ID } from "@codebot/contracts/ipc";
import { For, Match, Show, Switch } from "solid-js";
import { useText } from "../../text";
import { SidebarAgentRow } from "./SidebarAgentRow";
import { SidebarChannelRow } from "./SidebarChannelRow";
import { SidebarSectionDraft } from "./SidebarSectionEditor";
import { SidebarSectionHeader } from "./SidebarSectionHeader";
import { useSidebarScope } from "./sidebar-scope";

export function SidebarAgentSection(sectionProps: { sectionId: string; depth: number; stuckAbove?: number }) {
  const {
    customSectionById,
    dragOffset,
    filteredChatsBySection,
    listFiltered,
    props,
    sectionChildren,
    sectionDragClasses,
    sectionDropEnd,
    sectionIsCollapsed,
    sectionLabel,
  } = useSidebarScope();
  const { t } = useText();
  const sectionId = () => sectionProps.sectionId;
  const chats = () => filteredChatsBySection().get(sectionId()) ?? [];
  const custom = () => customSectionById().get(sectionId());
  const children = () => (custom() ? sectionChildren(sectionId()) : []);
  const name = () =>
    sectionId() === SIDEBAR_UNASSIGNED_SECTION_ID ? t("sidebar.section.unassigned") : (custom()?.name ?? "");
  const headed = () =>
    (Boolean(custom()) || props.layout.sections.length > 0) && !(listFiltered() && custom() && chats().length === 0);
  const collapsed = () => headed() && sectionIsCollapsed(sectionId());
  // Sticky folder headers stack under the headers of their parent folders. A filter (for example Unread) can
  // hide a parent header, so the offset counts only the headers that are drawn, not the nesting depth.
  // Otherwise the header sticks too low and covers the chat row below it.
  const stuckAbove = () => sectionProps.stuckAbove ?? 0;
  return (
    <Show when={name() && (chats().length > 0 || custom())}>
      <section
        class={[
          "sidebar-chat-group sidebar-section",
          { "sidebar-folder": Boolean(custom()) },
          sectionDragClasses(sectionId()),
        ]}
        style={`--sidebar-drag-y: ${dragOffset(sectionId()).y}px;`}
        aria-label={custom() ? sectionLabel(sectionId()) : name()}
        data-section-id={sectionId()}
        data-depth={custom() ? String(sectionProps.depth) : undefined}
        data-sticky-depth={custom() ? String(stuckAbove()) : undefined}
      >
        <Show when={headed()}>
          <SidebarSectionHeader sectionId={sectionId()} name={name()} depth={sectionProps.depth} />
        </Show>
        <div
          class="sidebar-section-collapse"
          data-collapsed={collapsed() ? "" : undefined}
          aria-hidden={collapsed() ? "true" : undefined}
          inert={collapsed() ? true : undefined}
        >
          <div
            id={`sidebar-section-body-${sectionId()}`}
            class={["sidebar-section-body", { "sidebar-drop-line-end": sectionDropEnd(sectionId()) }]}
          >
            <For each={chats()}>
              {(chat) => (
                <Switch>
                  <Match when={chat.kind === "agent" ? chat.agent : undefined}>
                    {(agent) => <SidebarAgentRow agent={agent()} />}
                  </Match>
                  <Match when={chat.kind === "channel" ? chat.channel : undefined}>
                    {(channel) => <SidebarChannelRow channel={channel()} />}
                  </Match>
                </Switch>
              )}
            </For>
            <For each={children()}>
              {(childId) => (
                <SidebarAgentSection
                  sectionId={childId}
                  depth={sectionProps.depth + 1}
                  stuckAbove={stuckAbove() + (headed() ? 1 : 0)}
                />
              )}
            </For>
            <Show when={custom()}>
              <SidebarSectionDraft parentId={sectionId()} />
            </Show>
          </div>
        </div>
      </section>
    </Show>
  );
}
