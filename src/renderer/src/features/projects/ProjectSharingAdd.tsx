import type { ProjectShareLevel } from "@codebot/contracts/ipc";
import { Button, Checkbox, Input, NativeSelect, Spinner } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal, For, Show } from "solid-js";
import type { ProjectSharingController } from "./project-sharing-controller";
import { levelLabelKey, SHARE_LEVELS } from "./project-sharing-model";
import { memberLabel, ShareAvatar } from "./project-sharing-people";

export function ProjectSharingAdd(props: { controller: ProjectSharingController; online: boolean }) {
  const { t } = useText();
  const controller = props.controller;
  const state = controller.state;
  const [query, setQuery] = createSignal("");
  const [focused, setFocused] = createSignal(0);
  const current = () =>
    state.view.kind === "add" ? state.view : { kind: "add" as const, ids: [], level: "view" as const };
  const taken = () => new Set(controller.draft()?.members.map((row) => row.memberId));
  const candidates = createMemo(() =>
    state.members
      .filter((member) => member.role === "member" && !member.disabled && !taken().has(member.id))
      .map((member) => ({ member, name: memberLabel(state.members, member.id) }))
      .sort((left, right) => left.name.localeCompare(right.name)),
  );
  const shown = createMemo(() => {
    const text = query().trim().toLowerCase();
    return candidates().filter(
      (entry) =>
        text === "" || entry.name.toLowerCase().includes(text) || entry.member.username.toLowerCase().includes(text),
    );
  });
  const selected = () => new Set(current().ids);
  const options: HTMLElement[] = [];

  function toggle(id: string): void {
    const next = selected();
    if (next.has(id)) next.delete(id);
    else next.add(id);
    controller.show({ kind: "add", ids: [...next], level: current().level });
  }

  function move(index: number): void {
    const last = shown().length - 1;
    const next = Math.max(0, Math.min(last, index));
    setFocused(next);
    options[next]?.focus();
  }

  function next(): void {
    if (current().ids.length === 0) return;
    const level = current().level;
    if (level === "manage") {
      controller.addPeople(current().ids, level, { all: true });
      controller.show({ kind: "list" });
      return;
    }
    controller.show({ kind: "pick", targets: current().ids, adding: { level } });
  }

  function onKeyDown(event: KeyboardEvent): void {
    if (event.key === "ArrowDown") move(focused() + 1);
    else if (event.key === "ArrowUp") move(focused() - 1);
    else if (event.key === "Home") move(0);
    else if (event.key === "End") move(shown().length - 1);
    else if (event.key === "Enter") next();
    else return;
    event.preventDefault();
  }

  return (
    <div class="project-sharing-add-page">
      <h3 class="project-sharing-title">{t("project.sharing.add.title")}</h3>
      <Show when={state.membersPhase === "loading"}>
        <div class="project-sharing-state" role="status">
          <Spinner size="sm" />
        </div>
      </Show>
      <Show when={state.membersPhase === "error"}>
        <div class="project-sharing-state" data-state="error">
          <p>{t("project.sharing.add.readError")}</p>
          <Button
            type="button"
            variant="secondary"
            disabled={!props.online}
            onClick={() => void controller.loadMembers()}
          >
            {t("common.retry")}
          </Button>
        </div>
      </Show>
      <Show when={state.membersPhase === "ready"}>
        <Input
          type="search"
          aria-label={t("project.sharing.add.search")}
          placeholder={t("project.sharing.add.search")}
          autocomplete="off"
          value={query()}
          onValueChange={setQuery}
        />
        <Show
          when={candidates().length > 0}
          fallback={<p class="project-sharing-empty">{t("project.sharing.add.empty")}</p>}
        >
          <Show
            when={shown().length > 0}
            fallback={<p class="project-sharing-empty">{t("project.sharing.add.noMatch")}</p>}
          >
            <ul class="project-share-picker" aria-label={t("project.sharing.add.title")} onKeyDown={onKeyDown}>
              <For each={shown()}>
                {(entry, index) => (
                  <li>
                    {/* biome-ignore lint/a11y/noLabelWithoutControl: the Checkbox component renders the input */}
                    <label
                      class="project-share-option"
                      data-selected={selected().has(entry.member.id) ? "" : undefined}
                    >
                      <Checkbox
                        ref={(element: HTMLInputElement) => {
                          options[index()] = element;
                        }}
                        checked={selected().has(entry.member.id)}
                        aria-label={t(
                          selected().has(entry.member.id) ? "project.sharing.selected" : "project.sharing.notSelected",
                          { name: entry.name },
                        )}
                        onFocus={() => setFocused(index())}
                        onChange={() => toggle(entry.member.id)}
                      />
                      <ShareAvatar member={entry.member} name={entry.name} />
                      <span class="project-share-name" title={entry.name}>
                        {entry.name}
                      </span>
                    </label>
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </Show>
        <p class="project-sharing-hint">{t("project.sharing.add.adminsHidden")}</p>
        <div class="project-sharing-level-field">
          <NativeSelect
            aria-label={t("project.sharing.add.title")}
            value={current().level}
            onChange={(event) => {
              const level = SHARE_LEVELS.find((option) => option === event.currentTarget.value);
              if (level) controller.show({ kind: "add", ids: current().ids, level });
            }}
          >
            <For each={SHARE_LEVELS}>{(level) => <option value={level}>{t(levelLabelKey(level))}</option>}</For>
          </NativeSelect>
          <p class="project-sharing-hint">{levelHint(current().level, t)}</p>
        </div>
      </Show>
      <div class="project-sharing-footer">
        <Button type="button" variant="ghost" onClick={() => controller.show({ kind: "list" })}>
          {t("project.sharing.pick.back")}
        </Button>
        <Button type="button" variant="default" disabled={current().ids.length === 0 || !props.online} onClick={next}>
          {t("project.sharing.add.next")}
        </Button>
      </div>
    </div>
  );
}

function levelHint(level: ProjectShareLevel, t: ReturnType<typeof useText>["t"]): string {
  return level === "view"
    ? t("project.sharing.level.view.hint")
    : level === "chat"
      ? t("project.sharing.level.chat.hint")
      : t("project.sharing.level.manage.hint");
}
