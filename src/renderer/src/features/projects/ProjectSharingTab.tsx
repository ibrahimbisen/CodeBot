import {
  PROJECT_SHARE_LIMITS,
  type ProjectShareEntry,
  type ProjectShareLevel,
  type ProjectSummary,
  type TeamMemberSummary,
} from "@codebot/contracts/ipc";
import {
  Alert,
  AlertActions,
  AlertContent,
  AlertDescription,
  AlertIcon,
  Button,
  ConfirmDialog,
  IconButton,
  Info,
  Input,
  NativeSelect,
  OctagonX,
  Plus,
  Spinner,
  Trash2,
  TriangleAlert,
  UsersRound,
  WifiOff,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal, For, Show } from "solid-js";
import { ProjectSharingAdd } from "./ProjectSharingAdd";
import { ProjectSharingPick } from "./ProjectSharingPick";
import type { ProjectSharingController } from "./project-sharing-controller";
import {
  chatCount,
  entryOf,
  fallsBackOf,
  levelHintKey,
  levelLabelKey,
  rowWarning,
  type SavePrompt,
  SHARE_LEVELS,
  type ShareLevelChoice,
  type SharingWarning,
  writerIds,
} from "./project-sharing-model";
import { memberLabel, ShareAvatar } from "./project-sharing-people";

const FILTER_FROM = 10;

export function ProjectSharingTab(props: {
  project: ProjectSummary;
  controller: ProjectSharingController;
  online: boolean;
  onOpenFolderLock: () => void;
  agentNames: ReadonlyMap<string, string>;
  listShareChats: Parameters<typeof ProjectSharingPick>[0]["listShareChats"];
}) {
  const { t } = useText();
  const controller = props.controller;
  const state = controller.state;
  const view = () => state.view;
  const ready = () => state.phase === "ready" && state.sharing !== null && state.draft !== null;
  const off = () => !props.online;

  return (
    <div class="project-sharing">
      <Show when={off()}>
        <Alert tone="warning" role="status" class="project-sharing-banner">
          <AlertIcon>
            <WifiOff />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{t("project.sharing.offline")}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <Show when={state.stale && ready()}>
        <Alert tone="warning" role="status" class="project-sharing-banner">
          <AlertIcon>
            <TriangleAlert />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{t("error.project.sharingStale")}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <Show when={state.error}>
        {(message) => (
          <Alert tone="danger" role="alert" class="project-sharing-banner">
            <AlertIcon>
              <OctagonX />
            </AlertIcon>
            <AlertContent>
              <AlertDescription>{message()}</AlertDescription>
            </AlertContent>
          </Alert>
        )}
      </Show>
      <Show when={state.readFailed}>
        <Alert tone="danger" role="alert" class="project-sharing-banner">
          <AlertIcon>
            <OctagonX />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{t("project.sharing.readError")}</AlertDescription>
          </AlertContent>
          <AlertActions>
            <Button type="button" variant="secondary" size="sm" disabled={off()} onClick={() => void controller.load()}>
              {t("common.retry")}
            </Button>
          </AlertActions>
        </Alert>
      </Show>
      <Show when={state.gone}>
        <Alert tone="warning" role="status" class="project-sharing-banner">
          <AlertIcon>
            <TriangleAlert />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{t("project.sharing.pick.gone")}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <Show when={state.phase === "loading" && state.sharing === null}>
        <div class="project-sharing-state" role="status" aria-live="polite">
          <Spinner size="sm" />
          <span class="project-sharing-sr">{t("common.loading")}</span>
        </div>
        <ListHeader controller={controller} disabled online={props.online} />
      </Show>
      <Show when={state.phase === "error" && state.sharing === null}>
        <div class="project-sharing-state" data-state="error">
          <p>{t("project.sharing.readError")}</p>
          <Button type="button" variant="secondary" disabled={off()} onClick={() => void controller.load()}>
            {t("common.retry")}
          </Button>
        </div>
      </Show>
      <Show when={ready()}>
        <Show when={view().kind === "list"}>
          <SharingList
            project={props.project}
            controller={controller}
            online={props.online}
            onOpenFolderLock={props.onOpenFolderLock}
          />
        </Show>
        <Show when={view().kind === "add"}>
          <ProjectSharingAdd controller={controller} online={props.online} />
        </Show>
        <Show when={view().kind === "pick"}>
          <ProjectSharingPick
            controller={controller}
            online={props.online}
            agentNames={props.agentNames}
            listShareChats={props.listShareChats}
            onOpenFolderLock={props.onOpenFolderLock}
          />
        </Show>
      </Show>
    </div>
  );
}

function ListHeader(props: {
  controller: ProjectSharingController;
  disabled: boolean;
  online: boolean;
  hint?: string | undefined;
}) {
  const { t } = useText();
  return (
    <header class="project-sharing-head">
      <p class="project-sharing-intro">{t("project.sharing.intro")}</p>
      <div class="project-sharing-add">
        <Button
          type="button"
          variant="secondary"
          disabled={props.disabled || !props.online}
          onClick={() => props.controller.show({ kind: "add", ids: [], level: "view" })}
        >
          <Plus />
          {t("project.sharing.add")}
        </Button>
        <Show when={props.hint}>{(hint) => <span class="project-sharing-hint">{hint()}</span>}</Show>
      </div>
    </header>
  );
}

function SharingList(props: {
  project: ProjectSummary;
  controller: ProjectSharingController;
  online: boolean;
  onOpenFolderLock: () => void;
}) {
  const { t } = useText();
  const controller = props.controller;
  const state = controller.state;
  const [filter, setFilter] = createSignal("");
  const people = () => state.members;
  const draft = () => state.draft;
  const sharing = () => state.sharing;
  const full = () => (draft()?.members.length ?? 0) >= PROJECT_SHARE_LIMITS.members;
  const rows = createMemo(() => {
    const query = filter().trim().toLowerCase();
    return (draft()?.members ?? [])
      .map((row) => ({ row, name: memberLabel(people(), row.memberId) }))
      .filter((entry) => query === "" || entry.name.toLowerCase().includes(query))
      .sort((left, right) => left.name.localeCompare(right.name));
  });
  const ownerName = () => {
    const sharingInfo = props.project.sharing;
    if (sharingInfo?.ownerName) return sharingInfo.ownerName;
    return props.project.ownerId === null ? t("project.sharing.ownerHost") : t("project.sharing.ownerLeft");
  };
  const off = () => !props.online;
  const empty = () =>
    draft()?.everyone === null && (draft()?.members.length ?? 0) === 0 && sharing()?.started.length === 0;
  const extraPrompts = () => {
    const base = sharing();
    const mine = draft();
    if (!base || !mine) return [];
    return promptsOf(base, mine).filter((prompt) => prompt.kind !== "row");
  };

  return (
    <div class="project-sharing-list">
      <ListHeader
        controller={controller}
        disabled={full()}
        online={props.online}
        hint={full() ? t("error.project.sharingLimit", { limit: PROJECT_SHARE_LIMITS.members }) : undefined}
      />
      <Show when={sharing()?.damaged}>
        <Alert tone="warning" role="status" class="project-sharing-banner">
          <AlertIcon>
            <TriangleAlert />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{t("project.sharing.damaged")}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <Show when={state.membersPhase === "error"}>
        <div class="project-sharing-state" data-state="error">
          <p>{t("project.sharing.add.readError")}</p>
          <Button type="button" variant="secondary" disabled={off()} onClick={() => void controller.loadMembers()}>
            {t("common.retry")}
          </Button>
        </div>
      </Show>
      <div class="project-sharing-owner">
        <span class="project-sharing-owner-label">{t("project.sharing.owner")}</span>
        <span class="project-sharing-owner-name" title={ownerName()}>
          {ownerName()}
        </span>
      </div>
      <Show when={(draft()?.members.length ?? 0) > FILTER_FROM}>
        <Input
          type="search"
          class="project-sharing-filter"
          aria-label={t("project.sharing.filter")}
          placeholder={t("project.sharing.filter")}
          autocomplete="off"
          value={filter()}
          onValueChange={setFilter}
        />
      </Show>
      <ul class="project-sharing-rows" aria-label={t("project.sharing.tab")}>
        <ShareRow
          memberId={null}
          name={t("project.sharing.everyone")}
          controller={controller}
          off={off()}
          everyoneExists={draft()?.everyone !== null}
        />
        <For each={rows()}>
          {(entry) => (
            <ShareRow
              memberId={entry.row.memberId}
              name={entry.name}
              members={people()}
              controller={controller}
              off={off()}
              everyoneExists={draft()?.everyone !== null}
            />
          )}
        </For>
      </ul>
      <Show when={empty()}>
        <p class="project-sharing-empty">{t("project.sharing.empty")}</p>
      </Show>
      <For each={extraPrompts()}>{(prompt) => <PromptAlert prompt={prompt} members={people()} />}</For>
      <p class="project-sharing-note">
        <Info aria-hidden="true" />
        {t("project.sharing.adminsNote")}
      </p>
      <div class="project-sharing-footer">
        <Show when={state.saved && !controller.dirty()}>
          <span class="project-settings-saved" role="status">
            {t("project.sharing.saved")}
          </span>
        </Show>
        <Button
          type="button"
          variant="ghost"
          disabled={!controller.dirty() || state.saving}
          onClick={controller.discard}
        >
          {t("common.cancel")}
        </Button>
        <Button
          type="button"
          variant="default"
          loading={state.saving}
          disabled={off() || !controller.dirty() || state.saving}
          onClick={() => void controller.save()}
        >
          {t("project.sharing.save")}
        </Button>
      </div>
    </div>
  );
}

function promptsOf(
  base: NonNullable<ProjectSharingController["state"]["sharing"]>,
  mine: NonNullable<ProjectSharingController["state"]["draft"]>,
): SavePrompt[] {
  const prompts: SavePrompt[] = [];
  if (base.everyone && !mine.everyone) prompts.push({ kind: "everyoneRemoved" });
  for (const stored of base.members) {
    if (mine.members.some((row) => row.memberId === stored.memberId)) continue;
    const back = fallsBackOf(base, mine, stored.memberId);
    if (back) prompts.push({ kind: "fallsBack", memberId: stored.memberId, ...back });
  }
  return prompts;
}

function ShareRow(props: {
  memberId: string | null;
  name: string;
  members?: TeamMemberSummary[];
  controller: ProjectSharingController;
  off: boolean;
  everyoneExists: boolean;
}) {
  const { t } = useText();
  const controller = props.controller;
  const entry = (): ProjectShareEntry | null => {
    const mine = controller.draft();
    return mine ? entryOf(mine, props.memberId) : null;
  };
  const level = (): ShareLevelChoice => entry()?.level ?? "none";
  const count = () => {
    const current = entry();
    return current ? chatCount(current.chats) : null;
  };
  const chatsText = () => {
    const current = entry();
    if (!current) return "";
    const picked = chatCount(current.chats);
    if (picked === null) return t("project.sharing.chats.all");
    return picked === 0 ? t("project.sharing.chats.none") : t("project.sharing.chats.count", { count: picked });
  };
  const nothing = () => entry() !== null && count() === 0;
  const warning = (): SharingWarning | null => {
    const base = controller.sharing();
    const mine = controller.draft();
    return base && mine ? rowWarning(base, mine, props.memberId) : null;
  };
  const options = (): ShareLevelChoice[] => (props.memberId === null ? ["none", ...SHARE_LEVELS] : [...SHARE_LEVELS]);
  const label = () =>
    t("project.sharing.row", { name: props.name, level: t(levelLabelKey(level())), chats: chatsText() });
  const hintId = `share-hint-${props.memberId ?? "everyone"}`;

  return (
    <li class="project-share-item" data-everyone={props.memberId === null ? "" : undefined}>
      {/* biome-ignore lint/a11y/useSemanticElements: a fieldset cannot lay out as a flex row here */}
      <div class="project-share-row" role="group" aria-label={label()}>
        <span class="project-share-who">
          <Show
            when={props.memberId !== null}
            fallback={<UsersRound class="project-share-everyone-icon" aria-hidden="true" />}
          >
            <ShareAvatar member={props.members?.find((member) => member.id === props.memberId)} name={props.name} />
          </Show>
          <span class="project-share-name" title={props.name}>
            {props.name}
          </span>
        </span>
        <NativeSelect
          class="project-share-level"
          aria-label={`${props.name}: ${t(levelLabelKey(level()))}`}
          value={level()}
          disabled={props.off}
          onChange={(event) => {
            const next = options().find((option) => option === event.currentTarget.value);
            if (next) controller.setLevel(props.memberId, next);
          }}
        >
          <For each={options()}>{(option) => <option value={option}>{t(levelLabelKey(option))}</option>}</For>
        </NativeSelect>
        <Show when={entry()}>
          <span class="project-share-chats" data-empty={nothing() ? "" : undefined}>
            {chatsText()}
          </span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            class="project-share-change"
            disabled={props.off || level() === "manage"}
            aria-describedby={level() === "manage" || nothing() ? hintId : undefined}
            onClick={() => controller.show({ kind: "pick", targets: [props.memberId], adding: null })}
          >
            {t("project.sharing.changeChats")}
          </Button>
        </Show>
        <Show when={props.memberId !== null}>
          <IconButton
            label={t("project.sharing.removeName", { name: props.name })}
            size="icon-sm"
            variant="ghost"
            disabled={props.off}
            onClick={() => controller.requestRemove(props.memberId ?? "")}
          >
            <Trash2 />
          </IconButton>
        </Show>
      </div>
      <Show when={entry()}>
        <Show when={level() === "manage"}>
          <p class="project-share-line" id={hintId}>
            {t("project.sharing.manageAll")}
          </p>
        </Show>
        <Show when={level() !== "manage" && nothing()}>
          <p class="project-share-line" data-tone="warning" id={hintId}>
            {t("project.sharing.nothingShared")}
          </p>
        </Show>
        <Show when={level() !== "manage" && !nothing() ? levelOf(level()) : null}>
          {(chosen) => <p class="project-share-line">{t(levelHintKey(chosen()))}</p>}
        </Show>
      </Show>
      <Show when={props.memberId !== null && props.everyoneExists}>
        <p class="project-share-line">{t("project.sharing.ownReplaces")}</p>
      </Show>
      <Show when={warning()}>{(current) => <RowWarning warning={current()} name={props.name} />}</Show>
    </li>
  );
}

function levelOf(level: ShareLevelChoice): ProjectShareLevel | null {
  return level === "none" ? null : level;
}

function RowWarning(props: { warning: SharingWarning; name: string }) {
  const { t } = useText();
  const text = () => {
    const current = props.warning;
    if (current.kind === "takesAwayLevel")
      return t("project.sharing.takesAwayLevel", { name: props.name, level: t(levelLabelKey(current.level)) });
    if (current.kind === "takesAwayEveryone") return t("project.sharing.takesAwayEveryone", { count: current.count });
    return t("project.sharing.takesAway", { name: props.name, count: current.count });
  };
  return (
    <p class="project-share-line" data-tone="warning" role="status">
      <TriangleAlert aria-hidden="true" />
      {text()}
    </p>
  );
}

function PromptAlert(props: { prompt: SavePrompt; members: TeamMemberSummary[] }) {
  return (
    <Alert tone="warning" role="status" class="project-sharing-banner">
      <AlertIcon>
        <TriangleAlert />
      </AlertIcon>
      <AlertContent>
        <AlertDescription>
          <PromptText prompt={props.prompt} members={props.members} />
        </AlertDescription>
      </AlertContent>
    </Alert>
  );
}

export function SharingDialogs(props: { controller: ProjectSharingController; onOpenFolderLock: () => void }) {
  const { t } = useText();
  const controller = props.controller;
  const state = controller.state;
  const removingName = () => memberLabel(state.members, state.removing ?? "");
  const removingEntry = () => {
    const base = controller.sharing();
    const memberId = state.removing;
    return base && memberId ? base.members.find((row) => row.memberId === memberId) : undefined;
  };
  const back = () => {
    const base = controller.sharing();
    const mine = controller.draft();
    const memberId = state.removing;
    return base && mine && memberId ? fallsBackOf(base, mine, memberId) : null;
  };
  const everyoneApplies = () => controller.draft()?.everyone !== null && controller.draft()?.everyone !== undefined;
  const startedLoses = () => {
    const base = controller.sharing();
    const memberId = state.removing;
    return Boolean(base && memberId && !everyoneApplies() && base.started.some((row) => row.memberId === memberId));
  };
  const trustNames = () => {
    const ids = state.trust ?? [];
    return ids.map((id) => (id === null ? t("project.sharing.everyone") : memberLabel(state.members, id))).join(", ");
  };
  const confirmCount = () => writerIds(controller.draft() ?? { everyone: null, members: [], hidden: {} }).length;

  return (
    <>
      <ConfirmDialog
        open={state.removing !== null}
        onCancel={controller.cancelRemove}
        tone="destructive"
        title={t("project.sharing.remove.title", { name: removingName() })}
        description={
          <>
            <Show when={back()} fallback={t("project.sharing.remove.body", { name: removingName() })}>
              {(fallback) => (
                <span data-tone="warning">
                  {t("project.sharing.fallsBack", {
                    name: removingName(),
                    level: t(levelLabelKey(fallback().level)),
                    chats: fallback().chats.all
                      ? t("project.sharing.chats.all")
                      : t("project.sharing.chats.count", { count: chatCount(fallback().chats) ?? 0 }),
                  })}
                </span>
              )}
            </Show>
            <Show when={everyoneApplies() && !back()}>
              <span class="project-sharing-sub">{t("project.sharing.remove.fallsBack", { name: removingName() })}</span>
            </Show>
            <Show when={startedLoses()}>
              <span class="project-sharing-sub">{t("project.sharing.everyoneRemoved")}</span>
            </Show>
            <Show when={removingEntry()?.level === "manage"}>
              <span class="project-sharing-sub">{t("project.sharing.remove.manager", { name: removingName() })}</span>
            </Show>
          </>
        }
        confirmLabel={t("project.sharing.remove.confirm")}
        cancelLabel={t("project.sharing.remove.cancel")}
        initialFocus="cancel"
        onConfirm={controller.confirmRemove}
      />
      <ConfirmDialog
        open={state.discarding}
        onCancel={controller.keepEditing}
        tone="default"
        title={t("project.sharing.discard")}
        confirmLabel={t("project.sharing.discard.confirm")}
        cancelLabel={t("project.sharing.discard.keep")}
        initialFocus="cancel"
        onConfirm={controller.discardAndClose}
      />
      <ConfirmDialog
        open={state.confirm !== null}
        onCancel={controller.cancelConfirm}
        tone="default"
        title={t("project.sharing.save")}
        description={
          <For each={state.confirm ?? []}>
            {(prompt) => (
              <span class="project-sharing-sub">
                <PromptText prompt={prompt} members={state.members} />
              </span>
            )}
          </For>
        }
        confirmLabel={t("project.sharing.save")}
        cancelLabel={t("common.cancel")}
        initialFocus="cancel"
        onConfirm={() => void controller.save({ confirmed: true })}
      />
      <ConfirmDialog
        open={state.trust !== null}
        onCancel={controller.cancelConfirm}
        tone="destructive"
        title={t("project.sharing.trust.title")}
        description={
          <>
            <span>{t("project.sharing.trust.body")}</span>
            <span class="project-sharing-sub">
              {t("project.sharing.trust.list", { count: confirmCount(), names: trustNames() })}
            </span>
          </>
        }
        confirmLabel={t("project.sharing.trust.confirm")}
        cancelLabel={t("project.sharing.trust.cancel")}
        alternativeLabel={t("project.sharing.trust.lock")}
        onAlternative={() => {
          controller.cancelConfirm();
          props.onOpenFolderLock();
        }}
        actionsLayout="stacked"
        initialFocus="cancel"
        onConfirm={() => void controller.save({ confirmed: true, trusted: true })}
      />
    </>
  );
}

function PromptText(props: { prompt: SavePrompt; members: TeamMemberSummary[] }) {
  const { t } = useText();
  const text = () => {
    const prompt = props.prompt;
    if (prompt.kind === "everyoneRemoved") return t("project.sharing.everyoneRemoved");
    if (prompt.kind === "fallsBack") {
      const picked = chatCount(prompt.chats);
      return t("project.sharing.fallsBack", {
        name: memberLabel(props.members, prompt.memberId),
        level: t(levelLabelKey(prompt.level)),
        chats: picked === null ? t("project.sharing.chats.all") : t("project.sharing.chats.count", { count: picked }),
      });
    }
    const name = prompt.memberId === null ? t("project.sharing.everyone") : memberLabel(props.members, prompt.memberId);
    const warning = prompt.warning;
    if (warning.kind === "takesAwayLevel")
      return t("project.sharing.takesAwayLevel", { name, level: t(levelLabelKey(warning.level)) });
    if (warning.kind === "takesAwayEveryone") return t("project.sharing.takesAwayEveryone", { count: warning.count });
    return t("project.sharing.takesAway", { name, count: warning.count });
  };
  return <>{text()}</>;
}
