import {
  PROJECT_SHARE_LIMIT_ERRORS,
  PROJECT_SHARE_LIMITS,
  type ProjectShareChats,
  type ProjectShareLevel,
  type ProjectSharing,
  type ProjectSharingChangedEvent,
  type SetProjectSharingInput,
  type TeamMemberSummary,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { createStore, flush, untrack } from "solid-js";
import {
  draftIsDirty,
  draftOf,
  draftToInput,
  limitOf,
  PICK_NOTHING,
  rebase,
  removeMember,
  type SavePrompt,
  type ShareLevelChoice,
  type SharingDraft,
  savePrompts,
  setEntryChats,
  setEntryLevel,
  setHidden,
  trustNeeded,
  writerIds,
} from "./project-sharing-model";

export type SharingErrorKind = "stale" | "needsTrust" | "unknownChat" | "unknownMember" | "other";

export function sharingErrorKind(error: unknown): SharingErrorKind {
  const message = error instanceof Error ? error.message : String(error);
  if (message.includes(sourceText("error.project.sharingStale"))) return "stale";
  if (message.includes(sourceText("error.project.sharingNeedsTrust"))) return "needsTrust";
  if (message.includes(sourceText("error.project.sharingUnknownChat"))) return "unknownChat";
  if (message.includes(sourceText("error.project.sharingUnknownMember"))) return "unknownMember";
  return "other";
}

export type SharingView =
  | { kind: "list" }
  | { kind: "add"; ids: string[]; level: ProjectShareLevel }
  | { kind: "pick"; targets: (string | null)[]; adding: { level: ProjectShareLevel } | null };

export interface SharingPort {
  getSharing(projectId: string): Promise<ProjectSharing>;
  setSharing(input: SetProjectSharingInput): Promise<ProjectSharing>;
  onSharingChanged(listener: (event: ProjectSharingChangedEvent) => void): () => void;
}

export interface SharingDeps {
  projectId: string;
  port: SharingPort;
  loadMembers: () => Promise<TeamMemberSummary[]>;
  messageOf: (error: unknown) => string;
  onSaved?: () => void;
  onDiscarded?: () => void;
}

type Phase = "loading" | "ready" | "error";
type MembersPhase = "loading" | "ready" | "error";

interface SharingState {
  phase: Phase;
  sharing: ProjectSharing | null;
  draft: SharingDraft | null;
  membersPhase: MembersPhase;
  members: TeamMemberSummary[];
  view: SharingView;
  saving: boolean;
  saved: boolean;
  error: string | null;
  readFailed: boolean;
  stale: boolean;
  confirm: SavePrompt[] | null;
  trust: (string | null)[] | null;
  removing: string | null;
  discarding: boolean;
  gone: boolean;
}

export function createProjectSharing(deps: SharingDeps) {
  const [state, setState] = createStore<SharingState>({
    phase: "loading",
    sharing: null,
    draft: null,
    membersPhase: "loading",
    members: [],
    view: { kind: "list" },
    saving: false,
    saved: false,
    error: null,
    readFailed: false,
    stale: false,
    confirm: null,
    trust: null,
    removing: null,
    discarding: false,
    gone: false,
  });
  let loadToken = 0;
  let disposed = false;

  const sharing = () => state.sharing;
  const draft = () => state.draft;
  const dirty = () => (state.sharing && state.draft ? draftIsDirty(state.sharing, state.draft) : false);

  async function load(): Promise<void> {
    const token = ++loadToken;
    setState((current) => {
      if (current.sharing === null) current.phase = "loading";
      current.error = null;
      current.readFailed = false;
    });
    try {
      const next = await deps.port.getSharing(deps.projectId);
      if (token !== loadToken || disposed) return;
      setState((current) => {
        current.phase = "ready";
        current.sharing = next;
        current.draft = draftOf(next);
        current.stale = false;
      });
    } catch {
      if (token !== loadToken || disposed) return;
      setState((current) => {
        if (current.sharing === null) current.phase = "error";
        else current.readFailed = true;
      });
    }
  }

  async function loadMembers(): Promise<void> {
    setState((current) => {
      current.membersPhase = "loading";
    });
    try {
      const list = await deps.loadMembers();
      if (disposed) return;
      setState((current) => {
        current.members = list;
        current.membersPhase = "ready";
      });
    } catch {
      if (disposed) return;
      setState((current) => {
        current.membersPhase = "error";
      });
    }
  }

  async function refreshKeepingDraft(): Promise<void> {
    const before = untrack(() => state.sharing);
    const mine = untrack(() => state.draft);
    try {
      const after = await deps.port.getSharing(deps.projectId);
      if (disposed) return;
      setState((current) => {
        current.sharing = after;
        current.draft = before && mine ? rebase(before, mine, after) : draftOf(after);
        current.stale = true;
        current.readFailed = false;
      });
    } catch {
      if (disposed) return;
      setState((current) => {
        current.readFailed = true;
      });
    }
  }

  function onEvent(event: ProjectSharingChangedEvent): void {
    if (event.projectId !== deps.projectId || untrack(() => state.saving)) return;
    if (untrack(dirty)) void refreshKeepingDraft();
    else void load();
  }

  function mutate(update: (current: SharingDraft) => SharingDraft): void {
    setState((current) => {
      if (current.draft) current.draft = update(current.draft);
      current.saved = false;
    });
  }

  function addPeople(memberIds: readonly string[], level: ProjectShareLevel, chats: ProjectShareChats): void {
    mutate((current) => {
      let next = current;
      for (const memberId of memberIds) {
        if (next.members.some((row) => row.memberId === memberId)) continue;
        next = setEntryLevel(next, memberId, level);
        next = setEntryChats(next, memberId, level === "manage" ? { all: true } : chats);
      }
      return next;
    });
  }

  function setLevel(memberId: string | null, level: ShareLevelChoice): void {
    mutate((current) => setEntryLevel(current, memberId, level));
  }

  function setChats(memberId: string | null, chats: ProjectShareChats): void {
    mutate((current) => setEntryChats(current, memberId, chats));
  }

  function setHiddenStarted(memberId: string, taskIds: readonly string[]): void {
    mutate((current) => setHidden(current, memberId, taskIds));
  }

  function requestRemove(memberId: string): void {
    setState((current) => {
      current.removing = memberId;
    });
  }

  function cancelRemove(): void {
    setState((current) => {
      current.removing = null;
    });
  }

  function confirmRemove(): void {
    const memberId = untrack(() => state.removing);
    if (memberId) mutate((current) => removeMember(current, memberId));
    cancelRemove();
  }

  function show(view: SharingView): void {
    setState((current) => {
      current.view = view;
    });
  }

  function discard(): void {
    setState((current) => {
      current.draft = current.sharing ? draftOf(current.sharing) : null;
      current.discarding = false;
      current.view = { kind: "list" };
    });
  }

  function discardAndClose(): void {
    discard();
    deps.onDiscarded?.();
  }

  function askDiscard(): void {
    setState((current) => {
      current.discarding = true;
    });
  }

  function keepEditing(): void {
    setState((current) => {
      current.discarding = false;
    });
  }

  async function send(trusted: boolean): Promise<boolean> {
    const base = untrack(() => state.sharing);
    const mine = untrack(() => state.draft);
    if (!base || !mine) return false;
    setState((current) => {
      current.saving = true;
      current.error = null;
      current.gone = false;
      current.confirm = null;
      current.trust = null;
    });
    try {
      const next = await deps.port.setSharing(draftToInput(base, mine, trusted));
      if (disposed) return true;
      setState((current) => {
        current.sharing = next;
        current.draft = draftOf(next);
        current.saved = true;
        current.stale = false;
        current.saving = false;
        current.view = { kind: "list" };
      });
      deps.onSaved?.();
      return true;
    } catch (error) {
      if (disposed) return false;
      const kind = sharingErrorKind(error);
      setState((current) => {
        current.saving = false;
      });
      if (kind === "needsTrust") {
        setState((current) => {
          current.trust = writerIds(mine);
        });
      } else if (kind === "stale") await refreshKeepingDraft();
      else if (kind === "unknownChat") {
        setState((current) => {
          current.gone = true;
        });
        await refreshKeepingDraft();
      } else if (kind === "unknownMember") {
        await Promise.all([refreshKeepingDraft(), loadMembers()]);
        setState((current) => {
          current.error = deps.messageOf(error);
        });
      } else
        setState((current) => {
          current.error = deps.messageOf(error);
        });
      return false;
    }
  }

  async function save(options: { confirmed?: boolean; trusted?: boolean } = {}): Promise<boolean> {
    flush();
    const base = untrack(() => state.sharing);
    const mine = untrack(() => state.draft);
    if (!base || !mine || untrack(() => state.saving)) return false;
    const limit = limitOf(base, mine);
    if (limit) {
      setState((current) => {
        current.error = sourceText(PROJECT_SHARE_LIMIT_ERRORS[limit], { limit: PROJECT_SHARE_LIMITS[limit] });
      });
      return false;
    }
    if (!options.confirmed) {
      const prompts = savePrompts(base, mine);
      if (prompts.length > 0) {
        setState((current) => {
          current.confirm = prompts;
        });
        return false;
      }
    }
    if (!options.trusted && trustNeeded(base, mine).length > 0) {
      setState((current) => {
        current.trust = trustNeeded(base, mine);
      });
      return false;
    }
    return send(options.trusted === true);
  }

  function cancelConfirm(): void {
    setState((current) => {
      current.confirm = null;
      current.trust = null;
    });
  }

  function start(): () => void {
    void load();
    void loadMembers();
    const stop = deps.port.onSharingChanged(onEvent);
    return () => {
      disposed = true;
      stop();
    };
  }

  return {
    state,
    sharing,
    draft,
    dirty,
    start,
    load,
    loadMembers,
    addPeople,
    setLevel,
    setChats,
    setHiddenStarted,
    requestRemove,
    cancelRemove,
    confirmRemove,
    show,
    discard,
    discardAndClose,
    askDiscard,
    keepEditing,
    save,
    cancelConfirm,
    emptyPick: PICK_NOTHING,
  };
}

export type ProjectSharingController = ReturnType<typeof createProjectSharing>;
