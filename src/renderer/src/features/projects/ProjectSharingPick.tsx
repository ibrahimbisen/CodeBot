import type { ProjectShareChat, ProjectShareLevel } from "@codebot/contracts/ipc";
import {
  Alert,
  AlertContent,
  AlertDescription,
  AlertIcon,
  Button,
  Check,
  ChevronDown,
  ChevronRight,
  ConfirmDialog,
  Input,
  RadioGroup,
  Spinner,
  TriangleAlert,
} from "@codebot/ui";
import { createListVirtualizer } from "@codebot/ui/components/createListVirtualizer";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, For, Match, onSettled, Show, Switch, untrack } from "solid-js";
import { projectChatDateLabel } from "./project-chat-date";
import { createShareChatPager, type ShareChatsPort } from "./project-sharing-chats";
import type { ProjectSharingController } from "./project-sharing-controller";
import { type NoticeLine, noticeLines, PICK_NOTHING, warningOf } from "./project-sharing-model";
import { memberLabel } from "./project-sharing-people";
import {
  ARCHIVED_GROUP_KEY,
  buildPickRows,
  chatKey,
  chatsOfAgent,
  chatsOfSearch,
  chatsOfSelection,
  isPicked,
  isRowKind,
  overLimit,
  type PickRow,
  type PickSelection,
  pickedCount,
  rowHeight,
  selectionOf,
  toggleChats,
} from "./project-sharing-pick";

type Mode = "all" | "picked";

export function ProjectSharingPick(props: {
  controller: ProjectSharingController;
  online: boolean;
  agentNames: ReadonlyMap<string, string>;
  listShareChats: ShareChatsPort["listShareChats"];
  onOpenFolderLock: () => void;
}) {
  const { t, format } = useText();
  const controller = props.controller;
  const view = untrack(() => controller.state.view);
  if (view.kind !== "pick") return null;
  const base = untrack(() => controller.sharing());
  const mine = untrack(() => controller.draft());
  if (!base || !mine) return null;
  const targets = view.targets;
  const adding = view.adding;
  const single = targets.length === 1 ? (targets[0] ?? null) : undefined;
  const existing =
    single === undefined ? null : single === null ? mine.everyone : mine.members.find((row) => row.memberId === single);
  const level: ProjectShareLevel = adding?.level ?? existing?.level ?? "view";
  const members = () => controller.state.members;
  const names = targets.map((id) => (id === null ? t("project.sharing.everyone") : memberLabel(members(), id)));
  const titleName = names.join(", ");
  const title =
    single === null ? t("project.sharing.pick.titleEveryone") : t("project.sharing.pick.title", { name: titleName });

  const [mode, setMode] = createSignal<Mode>(existing?.chats.all ? "all" : "picked");
  const [selection, setSelection] = createSignal<PickSelection>(
    selectionOf(adding || !existing ? PICK_NOTHING : existing.chats),
  );
  const own = new Set(mine.members.map((row) => row.memberId));
  const strangers = new Set(base.started.map((row) => row.memberId).filter((id) => !own.has(id)));
  const [hidden, setHidden] = createSignal<Record<string, string[]>>(
    Object.fromEntries(
      base.started
        .filter((row) => targets.includes(row.memberId) || (single === null && strangers.has(row.memberId)))
        .map((row) => [row.memberId, [...(mine.hidden[row.memberId] ?? row.hidden)]]),
    ),
  );
  const [query, setQuery] = createSignal("");
  const [folded, setFolded] = createSignal<ReadonlySet<string>>(new Set([ARCHIVED_GROUP_KEY]));
  const [focusedKey, setFocusedKey] = createSignal<string | null>(null);
  const [asking, setAsking] = createSignal<ProjectShareChat | null>(null);
  const personOfAsked = () => {
    const chat = asking();
    return chat ? (personOf(chat) ?? "") : "";
  };
  const [nothing, setNothing] = createSignal<"share" | "done" | null>(null);
  const [loadingAll, setLoadingAll] = createSignal(false);

  const pager = createShareChatPager({ listShareChats: props.listShareChats }, base.projectId);
  onSettled(() => {
    void pager.first();
  });

  const off = () => !props.online;
  const startedBy = (chat: ProjectShareChat) => chat.startedBy;
  const personOf = (chat: ProjectShareChat): string | null =>
    chat.startedBy.find((id) => targets.includes(id) || (single === null && strangers.has(id))) ?? null;
  const isHidden = (chat: ProjectShareChat): boolean => {
    const person = personOf(chat);
    return person !== null && chat.taskId !== null && (hidden()[person] ?? []).includes(chat.taskId);
  };
  const ticked = (chat: ProjectShareChat): boolean =>
    !isHidden(chat) && (isPicked(selection(), chat) || (personOf(chat) !== null && chat.taskId !== null));

  const rows = createMemo((): PickRow[] => {
    const groups = buildPickRows(pager.state.chats, selection(), {
      agentNames: props.agentNames,
      folded: folded(),
      query: query(),
      startedOf: startedBy,
      ...(single === null ? { excludeStartedBy: strangers } : {}),
    });
    if (single !== null) return groups;
    const extra = pager.state.chats.filter((chat) => chat.startedBy.some((id) => strangers.has(id)));
    if (extra.length === 0) return groups;
    return [
      ...groups,
      { kind: "section", key: "section:started" },
      ...extra.map(
        (chat): PickRow => ({
          kind: "chat",
          key: `started:${chatKey(chat)}`,
          chat,
          agentName: props.agentNames.get(chat.agentId) ?? "",
          startedName: memberLabel(members(), chat.startedBy.find((id) => strangers.has(id)) ?? ""),
        }),
      ),
    ];
  });

  let scroller: HTMLElement | undefined;
  const virtualizer = createListVirtualizer({
    rows: createMemo(() => rows().map((row) => ({ key: row.key, size: rowHeight(row) }))),
    getScrollElement: () => scroller,
    scrollMargin: () => 0,
    pinnedIndex: () => rows().findIndex((row) => row.key === focusedKey()),
    overscan: 8,
  });
  const rowAt = (key: string | null) => rows().find((row) => row.key === key);
  const rowId = (key: string) => `share-pick-${key.replace(/[^a-zA-Z0-9_-]/g, "_")}`;

  createEffect(
    () => ({ end: virtualizer.endIndex(), count: rows().length, next: pager.state.nextCursor }),
    ({ end, count, next }) => {
      if (next !== null && !pager.state.loadingMore && !pager.state.moreFailed && end >= count - 12) void pager.more();
    },
  );

  const total = () => pager.state.total;
  const limitReached = () => overLimit(selection());
  const anyTicked = () =>
    pickedCount(selection()) > 0 || pager.state.chats.some((chat) => personOf(chat) !== null && ticked(chat));
  const warning = () => {
    if (single === undefined) return null;
    const chats = mode() === "all" ? ({ all: true } as const) : chatsOfSelection(selection());
    return warningOf(base, { level, chats }, single);
  };
  const warningText = () => {
    const current = warning();
    if (!current) return null;
    if (current.kind === "takesAwayLevel")
      return t("project.sharing.takesAwayLevel", { name: titleName, level: t(`project.sharing.level.${level}`) });
    if (current.kind === "takesAwayEveryone") return t("project.sharing.takesAwayEveryone", { count: current.count });
    return t("project.sharing.takesAway", { name: titleName, count: current.count });
  };
  const mainTicked = () => pager.state.chats.some((chat) => chat.taskId === null && isPicked(selection(), chat));

  function flip(chat: ProjectShareChat): void {
    if (off() || mode() === "all") return;
    const person = personOf(chat);
    if (person !== null && chat.taskId !== null) {
      if (ticked(chat)) {
        setAsking(chat);
        return;
      }
      setHidden((current) => ({ ...current, [person]: (current[person] ?? []).filter((id) => id !== chat.taskId) }));
      return;
    }
    const on = !isPicked(selection(), chat);
    if (on && limitReached()) return;
    setSelection(toggleChats(selection(), [chat], on));
  }

  function hideAsked(): void {
    const chat = asking();
    setAsking(null);
    const person = chat ? personOf(chat) : null;
    if (!chat || person === null || chat.taskId === null) return;
    const taskId = chat.taskId;
    setHidden((current) => ({ ...current, [person]: [...new Set([...(current[person] ?? []), taskId])] }));
    setSelection(toggleChats(selection(), [chat], false));
  }

  function flipAgent(agentId: string): void {
    if (off() || mode() === "all") return;
    const shown = new Set(chatsOfSearch(pager.state.chats, query(), props.agentNames));
    const chats = chatsOfAgent(pager.state.chats, agentId).filter((chat) => shown.has(chat));
    const allOn = chats.length > 0 && chats.every((chat) => isPicked(selection(), chat));
    setSelection(toggleChats(selection(), chats, !allOn));
  }

  function fold(key: string): void {
    const next = new Set(folded());
    if (next.has(key)) next.delete(key);
    else next.add(key);
    setFolded(next);
  }

  async function selectAll(): Promise<void> {
    if (off() || mode() === "all") return;
    setLoadingAll(true);
    const done = await pager.all();
    setLoadingAll(false);
    if (done)
      setSelection(
        toggleChats(
          selection(),
          chatsOfSearch(pager.state.chats, query(), props.agentNames).filter((chat) => personOf(chat) === null),
          true,
        ),
      );
  }

  function commit(): void {
    const chats = mode() === "all" ? ({ all: true } as const) : chatsOfSelection(selection());
    if (adding)
      controller.addPeople(
        targets.flatMap((id) => (id === null ? [] : [id])),
        adding.level,
        chats,
      );
    else for (const target of targets) controller.setChats(target, chats);
    for (const [person, ids] of Object.entries(hidden())) controller.setHiddenStarted(person, ids);
  }

  function finish(kind: "share" | "done"): void {
    if (mode() === "picked" && !anyTicked() && nothing() === null && level !== "manage") {
      setNothing(kind);
      return;
    }
    setNothing(null);
    commit();
    if (kind === "share") void controller.save();
    else controller.show({ kind: "list" });
  }

  function back(): void {
    if (adding)
      controller.show({ kind: "add", ids: targets.flatMap((id) => (id === null ? [] : [id])), level: adding.level });
    else controller.show({ kind: "list" });
  }

  function onKeyDown(event: KeyboardEvent): void {
    const list = rows();
    if (list.length === 0) return;
    const index = Math.max(
      0,
      list.findIndex((row) => row.key === focusedKey()),
    );
    const row = list[index];
    const go = (next: number) => {
      const target = list[Math.max(0, Math.min(list.length - 1, next))];
      if (!target) return;
      setFocusedKey(target.key);
      queueMicrotask(() => virtualizer.reveal(list.indexOf(target), list.indexOf(target)));
    };
    if (event.key === "ArrowDown") go(index + 1);
    else if (event.key === "ArrowUp") go(index - 1);
    else if (event.key === "Home") go(0);
    else if (event.key === "End") go(list.length - 1);
    else if (event.key === "ArrowRight" && row && (row.kind === "agent" || row.kind === "archived") && row.folded)
      fold(row.kind === "agent" ? row.agentId : ARCHIVED_GROUP_KEY);
    else if (event.key === "ArrowLeft" && row && (row.kind === "agent" || row.kind === "archived") && !row.folded)
      fold(row.kind === "agent" ? row.agentId : ARCHIVED_GROUP_KEY);
    else if (event.key === " " && row) {
      if (row.kind === "chat") flip(row.chat);
      else if (row.kind === "agent") flipAgent(row.agentId);
      else if (row.kind === "archived") fold(ARCHIVED_GROUP_KEY);
    } else return;
    event.preventDefault();
  }

  const dateOf = (chat: ProjectShareChat) =>
    chat.updatedAt ? projectChatDateLabel(chat.updatedAt, new Date(), t, format) : "";
  const labelOf = (row: Extract<PickRow, { kind: "chat" }>) =>
    t(ticked(row.chat) ? "project.sharing.selected" : "project.sharing.notSelected", {
      name: t("project.sharing.pick.row", {
        title: row.chat.taskId === null ? t("project.sharing.pick.main") : row.chat.title,
        agent: row.agentName,
        date: dateOf(row.chat),
      }),
    });
  function noticeText(key: NoticeLine["key"], count: number): string {
    switch (key) {
      case "project.sharing.pick.notice.screen":
        return t("project.sharing.pick.notice.screen", { name: titleName });
      case "project.sharing.pick.notice.files":
        return t("project.sharing.pick.notice.files", { name: titleName });
      case "project.sharing.pick.notice.cost":
        return t("project.sharing.pick.notice.cost", { name: titleName });
      case "project.sharing.pick.notice.autoApprove":
        return t("project.sharing.pick.notice.autoApprove", { count });
      default:
        return t(key);
    }
  }
  const lockLink = () => (
    <Button type="button" variant="link" size="xs" class="project-pick-link" onClick={props.onOpenFolderLock}>
      {t("project.sharing.pick.lockLink")}
    </Button>
  );

  return (
    <div class="project-sharing-pick">
      <h3 class="project-sharing-title" title={title}>
        {title}
      </h3>
      <Show when={warningText()}>
        {(text) => (
          <Alert tone="warning" role="status" class="project-sharing-banner">
            <AlertIcon>
              <TriangleAlert />
            </AlertIcon>
            <AlertContent>
              <AlertDescription>{text()}</AlertDescription>
            </AlertContent>
          </Alert>
        )}
      </Show>
      <RadioGroup.Root
        class="project-pick-modes"
        aria-label={title}
        value={mode()}
        disabled={off() || level === "manage"}
        onChange={(value) => setMode(value === "all" ? "all" : "picked")}
      >
        <For each={["all", "picked"] as const}>
          {(option) => (
            <RadioGroup.Item class="project-access-option project-pick-mode" value={option}>
              <RadioGroup.ItemInput />
              <RadioGroup.ItemControl class="project-access-card">
                <span class="project-access-dot" aria-hidden="true" />
                <RadioGroup.ItemLabel class="project-access-name">
                  {option === "all" ? t("project.sharing.pick.all") : t("project.sharing.pick.picked")}
                </RadioGroup.ItemLabel>
              </RadioGroup.ItemControl>
            </RadioGroup.Item>
          )}
        </For>
      </RadioGroup.Root>
      <Show when={mode() === "all"}>
        <p class="project-sharing-hint">{t("project.sharing.pick.allNote", { name: titleName })}</p>
      </Show>
      <Show when={mode() === "picked"}>
        <div class="project-pick-tools">
          <p class="project-pick-count" role="status" aria-live="polite">
            {t("project.sharing.pick.count", { selected: pickedCount(selection()), total: total() })}
          </p>
          <Input
            type="search"
            class="project-pick-search"
            aria-label={t("project.sharing.pick.search")}
            placeholder={t("project.sharing.pick.search")}
            autocomplete="off"
            value={query()}
            disabled={pager.state.phase !== "ready"}
            onValueChange={setQuery}
          />
          <Button
            type="button"
            variant="secondary"
            size="sm"
            disabled={off() || pager.state.phase !== "ready" || loadingAll() || limitReached()}
            onClick={() => void selectAll()}
          >
            {loadingAll() ? t("project.sharing.pick.loadingAll") : t("project.sharing.pick.selectAll")}
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={off() || pickedCount(selection()) === 0}
            onClick={() => setSelection(selectionOf(PICK_NOTHING))}
          >
            {t("project.sharing.pick.clear")}
          </Button>
        </div>
        <Show when={limitReached()}>
          <p class="project-sharing-hint" data-tone="warning">
            {t("project.sharing.pick.limit")}
          </p>
        </Show>
        <Switch>
          <Match when={pager.state.phase === "loading"}>
            <div class="project-sharing-state" role="status">
              <Spinner size="sm" />
              <span class="project-sharing-sr">{t("common.loading")}</span>
            </div>
          </Match>
          <Match when={pager.state.phase === "error"}>
            <div class="project-sharing-state" data-state="error">
              <p>{t("project.sharing.pick.readError")}</p>
              <Button type="button" variant="secondary" disabled={off()} onClick={() => void pager.first()}>
                {t("common.retry")}
              </Button>
            </div>
          </Match>
          <Match when={pager.state.chats.length === 0}>
            <p class="project-sharing-empty">{t("project.sharing.pick.noAgents")}</p>
          </Match>
          <Match when={true}>
            {/* biome-ignore lint/a11y/useAriaActivedescendantWithTabindex: the tree is focused with tabindex 0 and keys move the active row */}
            <div
              ref={(element) => {
                scroller = element;
              }}
              class="project-pick-tree"
              role="tree"
              aria-multiselectable="true"
              aria-label={t("project.sharing.pick.title", { name: titleName })}
              aria-activedescendant={focusedKey() ? rowId(focusedKey() ?? "") : undefined}
              tabindex="0"
              onKeyDown={onKeyDown}
              onFocus={() => {
                if (focusedKey() === null) setFocusedKey(rows()[0]?.key ?? null);
              }}
            >
              <div class="project-pick-canvas" style={{ height: `${virtualizer.totalSize()}px` }}>
                <For each={virtualizer.items()} keyed={(item) => item.key}>
                  {(item) => {
                    const row = createMemo(() => rowAt(String(item().key)));
                    return (
                      <Show when={row()}>
                        {(current) => (
                          <PickRowView
                            row={current()}
                            top={item().start}
                            id={rowId(current().key)}
                            focused={focusedKey() === current().key}
                            ticked={(chat) => ticked(chat)}
                            label={labelOf}
                            date={dateOf}
                            startedTag={(chat, known) => {
                              if (known) return known;
                              const person = personOf(chat);
                              return person === null ? null : memberLabel(members(), person);
                            }}
                            disabled={off() || mode() === "all"}
                            limited={limitReached()}
                            agentTicked={(agentId) => {
                              const shown = new Set(chatsOfSearch(pager.state.chats, query(), props.agentNames));
                              const chats = chatsOfAgent(pager.state.chats, agentId).filter((chat) => shown.has(chat));
                              return chats.length > 0 && chats.every((chat) => isPicked(selection(), chat));
                            }}
                            onFocus={(key) => setFocusedKey(key)}
                            onChat={flip}
                            onAgent={flipAgent}
                            onFold={fold}
                          />
                        )}
                      </Show>
                    );
                  }}
                </For>
              </div>
              <Show when={pager.state.loadingMore}>
                <div class="project-pick-more" role="status">
                  <Spinner size="sm" />
                </div>
              </Show>
              <Show when={pager.state.moreFailed}>
                <div class="project-pick-more" data-state="error">
                  <span>{t("project.sharing.pick.moreError")}</span>
                  <Button type="button" variant="link" size="xs" onClick={() => void pager.more()}>
                    {t("common.retry")}
                  </Button>
                </div>
              </Show>
            </div>
            <Show when={mainTicked()}>
              <p class="project-sharing-hint">{t("project.sharing.pick.mainChatReports")}</p>
            </Show>
            <p class="project-sharing-hint">{t("project.sharing.pick.newNote")}</p>
          </Match>
        </Switch>
      </Show>
      <section class="project-pick-notice" aria-labelledby="project-pick-notice-title">
        <h4 id="project-pick-notice-title" class="project-pick-notice-title">
          <TriangleAlert aria-hidden="true" />
          {t("project.sharing.pick.notice.title")}
        </h4>
        <ul class="project-pick-notice-list">
          <For each={noticeLines(base.exposure, level)}>
            {(line) => (
              <li data-tone={line.warn ? "warning" : undefined}>
                {noticeText(line.key, line.count ?? 0)}
                <Show when={line.lock}>{lockLink()}</Show>
              </li>
            )}
          </For>
        </ul>
      </section>
      <div class="project-sharing-footer">
        <Button type="button" variant="ghost" onClick={back}>
          {t("project.sharing.pick.back")}
        </Button>
        <Button
          type="button"
          variant="default"
          disabled={off() || (mode() === "picked" && pager.state.phase === "error")}
          onClick={() => finish(adding ? "share" : "done")}
        >
          {adding ? t("project.sharing.pick.share") : t("project.sharing.pick.saveChats")}
        </Button>
      </div>
      <ConfirmDialog
        open={asking() !== null}
        onCancel={() => setAsking(null)}
        tone="default"
        title={t("project.sharing.pick.untickStarted", {
          name: memberLabel(members(), personOfAsked()),
        })}
        confirmLabel={t("project.sharing.pick.hide")}
        cancelLabel={t("common.cancel")}
        initialFocus="cancel"
        onConfirm={hideAsked}
      />
      <ConfirmDialog
        open={nothing() !== null}
        onCancel={() => setNothing(null)}
        tone="default"
        title={t("project.sharing.pick.nothing", { name: titleName })}
        confirmLabel={t("project.sharing.pick.shareAnyway")}
        cancelLabel={t("project.sharing.pick.back")}
        initialFocus="cancel"
        onConfirm={() => finish(nothing() ?? "done")}
      />
    </div>
  );
}

function PickRowView(props: {
  row: PickRow;
  top: number;
  id: string;
  focused: boolean;
  ticked: (chat: ProjectShareChat) => boolean;
  label: (row: Extract<PickRow, { kind: "chat" }>) => string;
  date: (chat: ProjectShareChat) => string;
  startedTag: (chat: ProjectShareChat, known: string | undefined) => string | null;
  disabled: boolean;
  limited: boolean;
  agentTicked: (agentId: string) => boolean;
  onFocus: (key: string) => void;
  onChat: (chat: ProjectShareChat) => void;
  onAgent: (agentId: string) => void;
  onFold: (key: string) => void;
}) {
  const { t } = useText();
  const row = () => props.row;
  const agentRow = createMemo(() => {
    const current = row();
    return isRowKind(current, "agent") ? current : null;
  });
  const archivedRow = createMemo(() => {
    const current = row();
    return isRowKind(current, "archived") ? current : null;
  });
  const chatRow = createMemo(() => {
    const current = row();
    return isRowKind(current, "chat") ? current : null;
  });
  return (
    <Switch>
      <Match when={agentRow()}>
        {(agent) => (
          // biome-ignore lint/a11y/useKeyWithClickEvents: keys are handled by the tree
          // biome-ignore lint/a11y/useFocusableInteractive: the tree holds focus and points to the row
          <div
            id={props.id}
            class="project-pick-row"
            data-kind="agent"
            data-focused={props.focused ? "" : undefined}
            role="treeitem"
            aria-level="1"
            aria-expanded={agent().folded ? "false" : "true"}
            aria-selected={props.agentTicked(agent().agentId) ? "true" : "false"}
            style={{ top: `${props.top}px`, height: `${rowHeight(agent())}px` }}
            onClick={() => {
              props.onFocus(agent().key);
              props.onFold(agent().agentId);
            }}
          >
            {agent().folded ? <ChevronRight aria-hidden="true" /> : <ChevronDown aria-hidden="true" />}
            <span class="project-pick-agent" title={agent().name}>
              {agent().name}
            </span>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              class="project-pick-all"
              tabindex="-1"
              disabled={props.disabled}
              aria-pressed={props.agentTicked(agent().agentId) ? "true" : "false"}
              onClick={(event) => {
                event.stopPropagation();
                props.onAgent(agent().agentId);
              }}
            >
              <span
                class="project-share-tick"
                data-on={props.agentTicked(agent().agentId) ? "" : undefined}
                aria-hidden="true"
              >
                <Show when={props.agentTicked(agent().agentId)}>
                  <Check />
                </Show>
              </span>
              {t("project.sharing.pick.allOfAgent", { agent: agent().name })}
            </Button>
          </div>
        )}
      </Match>
      <Match when={archivedRow()}>
        {(group) => (
          // biome-ignore lint/a11y/useKeyWithClickEvents: keys are handled by the tree
          // biome-ignore lint/a11y/useFocusableInteractive: the tree holds focus and points to the row
          <div
            id={props.id}
            class="project-pick-row"
            data-kind="agent"
            data-focused={props.focused ? "" : undefined}
            role="treeitem"
            aria-level="1"
            aria-expanded={group().folded ? "false" : "true"}
            style={{ top: `${props.top}px`, height: `${rowHeight(group())}px` }}
            onClick={() => {
              props.onFocus(group().key);
              props.onFold(ARCHIVED_GROUP_KEY);
            }}
          >
            {group().folded ? <ChevronRight aria-hidden="true" /> : <ChevronDown aria-hidden="true" />}
            <span class="project-pick-agent">{t("project.sharing.pick.archived", { count: group().count })}</span>
          </div>
        )}
      </Match>
      <Match when={row().kind === "section"}>
        <div
          id={props.id}
          class="project-pick-row"
          data-kind="section"
          role="presentation"
          style={{ top: `${props.top}px`, height: `${rowHeight(row())}px` }}
        >
          <span class="project-pick-agent">{t("project.sharing.startedPart")}</span>
        </div>
      </Match>
      <Match when={chatRow()}>
        {(chat) => (
          // biome-ignore lint/a11y/useKeyWithClickEvents: keys are handled by the tree
          // biome-ignore lint/a11y/useFocusableInteractive: the tree holds focus and points to the row
          <div
            id={props.id}
            class="project-pick-row"
            data-kind="chat"
            data-focused={props.focused ? "" : undefined}
            data-disabled={props.disabled ? "" : undefined}
            role="treeitem"
            aria-level="2"
            aria-selected={props.ticked(chat().chat) ? "true" : "false"}
            aria-label={props.label(chat())}
            style={{ top: `${props.top}px`, height: `${rowHeight(chat())}px` }}
            onClick={() => {
              props.onFocus(chat().key);
              props.onChat(chat().chat);
            }}
          >
            <span class="project-share-tick" data-on={props.ticked(chat().chat) ? "" : undefined} aria-hidden="true">
              <Show when={props.ticked(chat().chat)}>
                <Check />
              </Show>
            </span>
            <span class="project-pick-title" title={chat().chat.taskId === null ? undefined : chat().chat.title}>
              {chat().chat.taskId === null ? t("project.sharing.pick.main") : chat().chat.title}
            </span>
            <Show when={chat().chat.taskId === null}>
              <span class="project-pick-sub">{t("project.sharing.pick.mainHint")}</span>
            </Show>
            <Show when={props.startedTag(chat().chat, chat().startedName)}>
              {(name) => <span class="project-pick-tag">{t("project.sharing.pick.startedBy", { name: name() })}</span>}
            </Show>
            <span class="project-pick-date">{props.date(chat().chat)}</span>
          </div>
        )}
      </Match>
    </Switch>
  );
}
