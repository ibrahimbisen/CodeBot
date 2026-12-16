import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import { buttonVariants, ContextMenu, Input, PencilLine, Split, X } from "@codebot/ui";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import type { AvatarMood } from "../../bloub-avatar";
import type { AgentProfile } from "../../data";
import { useText } from "../../text";
import { AgentAvatar } from "../agents/AgentAvatar";
import { ThreadStatusText } from "../conversation/threads/ThreadStatusMark";
import { ThreadTitle } from "../conversation/threads/ThreadTitle";
import { type ThreadItem, threadBusy } from "../conversation/threads/thread-types";
import { SidebarAgentIndicator } from "./SidebarAgentIndicator";
import { sidebarMessageTime } from "./sidebar-filtering";
import { useSidebarScope } from "./sidebar-scope";
import type { SidebarAgentState, SidebarAgentThreads } from "./sidebar-types";

const RENAME_FOCUS_GUARD = 400;

function threadState(thread: ThreadItem): SidebarAgentState | undefined {
  const status = thread.status;
  if (status.kind === "waiting") return { kind: "waiting", reason: status.reason, detail: null };
  if (status.kind === "working") return { kind: "working" };
  const unread = thread.unread ?? 0;
  return unread > 0 ? { kind: "unread", count: unread } : undefined;
}

function ThreadAgentAvatar(props: { agent: AgentProfile; thread: ThreadItem; mood: AvatarMood }) {
  const busy = () => threadBusy(props.thread.status);
  const state = () => threadState(props.thread);
  return (
    <span class="agent-row-avatar" data-working={busy() ? "" : undefined}>
      <AgentAvatar
        agent={props.agent}
        motion="idle"
        mood={busy() ? "working" : props.mood === "working" ? "idle" : props.mood}
        workingFaces
      />
      <span class="sidebar-thread-agent-badge" aria-hidden="true">
        <Split />
      </span>
      <SidebarAgentIndicator state={state} />
    </span>
  );
}

function ThreadAgentRow(props: {
  model: SidebarAgentThreads;
  agent: AgentProfile;
  thread: ThreadItem;
  current: boolean;
  mood: AvatarMood;
}) {
  const { props: sidebar, sidebarClickIsSuppressed } = useSidebarScope();
  const { t, format } = useText();
  const [renaming, setRenaming] = createSignal(false);
  let editing = false;
  let renameAt = Number.NEGATIVE_INFINITY;
  const startRename = () => {
    editing = true;
    renameAt = performance.now();
    setRenaming(true);
  };
  const finishRename = (value: string | null) => {
    if (!editing) return;
    editing = false;
    setRenaming(false);
    const title = value?.trim();
    if (title && title !== props.thread.title) props.model.onRename?.(props.agent.id, props.thread.id, title);
  };
  const time = () => sidebarMessageTime(props.thread.updatedAt, format);
  const rowClass = () => [
    buttonVariants({ variant: "ghost" }),
    "agent-row",
    "sidebar-thread-agent-row",
    { "agent-row-active": props.current },
  ];
  return (
    <Show
      when={renaming()}
      fallback={
        <ContextMenu.Root modal={false}>
          <ContextMenu.Trigger
            as="button"
            type="button"
            class={rowClass()}
            aria-label={t("sidebar.threads.row", { title: props.thread.title, name: props.agent.name })}
            aria-current={props.current ? "page" : undefined}
            data-cuelume-navigate=""
            onClick={(event: MouseEvent) => {
              if (sidebarClickIsSuppressed(event)) return;
              props.model.onOpen(props.agent.id, props.thread.id);
            }}
          >
            <ThreadAgentAvatar agent={props.agent} thread={props.thread} mood={props.mood} />
            <span class="agent-row-copy">
              <span class="agent-row-heading">
                <span class="agent-row-title">
                  <span class="agent-row-name">
                    <strong>
                      <ThreadTitle class="sidebar-thread-agent-title" title={props.thread.title} />
                    </strong>
                  </span>
                </span>
                <Show when={!sidebar.compact}>
                  <span class="agent-row-time">{time()}</span>
                </Show>
              </span>
              <span class="agent-row-preview" dir="auto">
                {props.agent.name}
              </span>
            </span>
            <ThreadStatusText status={props.thread.status} unread={props.thread.unread} />
          </ContextMenu.Trigger>
          <ContextMenu.Portal>
            <ContextMenu.Content class="agent-context-menu" aria-label={t("conversation.threads.actions")}>
              <Show when={props.model.onRename}>
                <ContextMenu.Item onSelectAfterClose={startRename}>
                  <PencilLine class="agent-context-icon size-4" aria-hidden="true" />
                  <span>{t("common.rename")}</span>
                </ContextMenu.Item>
              </Show>
              <Show when={props.model.onCloseTab}>
                {(close) => (
                  <ContextMenu.Item onSelect={() => close()(props.agent.id, props.thread.id)}>
                    <X class="agent-context-icon size-4" aria-hidden="true" />
                    <span>{t("sidebar.threads.close")}</span>
                  </ContextMenu.Item>
                )}
              </Show>
            </ContextMenu.Content>
          </ContextMenu.Portal>
        </ContextMenu.Root>
      }
    >
      <div class={rowClass()} data-renaming="">
        <ThreadAgentAvatar agent={props.agent} thread={props.thread} mood={props.mood} />
        <span class="agent-row-copy">
          <Input
            ref={(field: HTMLInputElement) =>
              requestAnimationFrame(() => {
                field.focus();
                field.select();
              })
            }
            class="sidebar-thread-agent-rename"
            size="sm"
            dir="auto"
            aria-label={t("conversation.threads.name")}
            maxlength={INPUT_LIMITS.agentTaskTitle}
            defaultValue={props.thread.title}
            onKeyDown={(event: KeyboardEvent & { currentTarget: HTMLInputElement }) => {
              if (event.key === "Enter") {
                event.preventDefault();
                finishRename(event.currentTarget.value);
              } else if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                finishRename(null);
              }
            }}
            onBlur={(event: FocusEvent & { currentTarget: HTMLInputElement }) => {
              const field = event.currentTarget;
              if (performance.now() - renameAt < RENAME_FOCUS_GUARD) {
                requestAnimationFrame(() => field.focus());
                return;
              }
              finishRename(field.value);
            }}
          />
        </span>
      </div>
    </Show>
  );
}

/** The open thread tabs of an agent, shown as agent rows right after the agent row. */
export function SidebarThreadAgentRows(rowProps: {
  model: SidebarAgentThreads;
  agent: AgentProfile;
  mood: AvatarMood;
}) {
  const tabs = createMemo(() => rowProps.model.tabs?.(rowProps.agent.id) ?? []);
  createEffect(
    () => rowProps.model.tabsPending?.(rowProps.agent.id) === true,
    (pending) => {
      if (pending) rowProps.model.load(rowProps.agent.id);
    },
  );
  return (
    <Show when={tabs().length > 0}>
      <div class="sidebar-thread-agents">
        <For each={tabs()} keyed={(thread) => thread.id}>
          {(thread) => (
            <ThreadAgentRow
              model={rowProps.model}
              agent={rowProps.agent}
              thread={thread()}
              current={rowProps.model.openId(rowProps.agent.id) === thread().id}
              mood={rowProps.mood}
            />
          )}
        </For>
      </div>
    </Show>
  );
}
