import type { IncomingChatInvitation } from "@codebot/contracts/chat-invitations";
import type { InvitationsPort } from "./invitations-port";

type TimerHandle = ReturnType<typeof setTimeout>;

export const INVITATION_SEEN_DELAY_MS = 1_000;
export const INVITATION_NOTICE_MS = 12_000;

export type InvitationNoticeKind = "declined" | "blocked" | "takenBack" | "invalid";

export function errorHasCode(error: unknown, code: string): boolean {
  if (typeof error === "string") return error.includes(code);
  if (typeof error !== "object" || error === null) return false;
  if ("code" in error && error.code === code) return true;
  return "message" in error && typeof error.message === "string" && error.message.includes(code);
}

export interface InvitationNotice {
  kind: InvitationNoticeKind;
  inviteId: string;
  userId: string;
  name: string | null;
  error: string | null;
  pending: boolean;
}

export interface InvitationsSnapshot {
  supported: boolean;
  invitations: readonly IncomingChatInvitation[];
  pending: Readonly<Record<string, "accept" | "decline">>;
  errors: Readonly<Record<string, string>>;
  notice: InvitationNotice | null;
}

export interface InvitationsStoreEnv {
  port: Pick<InvitationsPort, "list" | "seen" | "accept" | "decline">;
  openChat: (serverId: string, hostName: string | null) => void;
  /** After the person accepted an invitation to a whole server: the server is in the list, show it. */
  openServer?: (serverId: string) => void;
  errorText: (error: unknown, kind: "accept" | "decline" | "block", name: string | null) => string;
  setTimer?: (run: () => void, ms: number) => TimerHandle;
  clearTimer?: (handle: TimerHandle) => void;
}

const EMPTY: InvitationsSnapshot = { supported: false, invitations: [], pending: {}, errors: {}, notice: null };

export function newestFirst(list: readonly IncomingChatInvitation[]): IncomingChatInvitation[] {
  return [...list].sort((a, b) => b.createdAt - a.createdAt);
}

export function createInvitationsStore(env: InvitationsStoreEnv) {
  const setTimer = env.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer = env.clearTimer ?? ((handle) => clearTimeout(handle));
  const listeners = new Set<() => void>();
  let state: InvitationsSnapshot = EMPTY;
  let generation = 0;
  let reading = false;
  let readAgain = false;
  let hidden = new Set<string>();
  const seenSent = new Set<string>();
  const seenTimers = new Map<string, TimerHandle>();
  const seenWanted = new Set<string>();

  function set(next: Partial<InvitationsSnapshot>): void {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  }

  function without<T>(record: Readonly<Record<string, T>>, key: string): Record<string, T> {
    const { [key]: _removed, ...rest } = record;
    return rest;
  }

  function sender(inviteId: string): IncomingChatInvitation | undefined {
    return state.invitations.find((item) => item.inviteId === inviteId);
  }

  async function refresh(): Promise<void> {
    if (reading) {
      readAgain = true;
      return;
    }
    reading = true;
    const mine = generation;
    try {
      do {
        readAgain = false;
        let answer: Awaited<ReturnType<InvitationsStoreEnv["port"]["list"]>>;
        try {
          answer = await env.port.list();
        } catch {
          break;
        }
        if (mine !== generation) return;
        apply(answer.supported, answer.invitations);
      } while (readAgain && mine === generation);
    } finally {
      if (mine === generation) reading = false;
    }
  }

  function apply(supported: boolean, incoming: readonly IncomingChatInvitation[]): void {
    const ids = new Set(incoming.map((item) => item.inviteId));
    hidden = new Set([...hidden].filter((id) => ids.has(id)));
    const gone = state.invitations.filter(
      (item) => !ids.has(item.inviteId) && !acceptedHere.has(item.inviteId) && !declinedHere.has(item.inviteId),
    );
    let pending = state.pending;
    let errors = state.errors;
    for (const id of Object.keys(errors)) if (!ids.has(id)) errors = without(errors, id);
    for (const id of Object.keys(pending)) if (!ids.has(id) && !acceptedHere.has(id)) pending = without(pending, id);
    for (const id of [...seenWanted]) if (!ids.has(id)) stopSeen(id);
    const first = gone[0];
    const notice = first ? makeNotice("takenBack", first) : state.notice;
    set({
      supported,
      invitations: newestFirst(incoming).filter((item) => !hidden.has(item.inviteId)),
      pending,
      errors,
      notice,
    });
    if (first) armNotice();
    for (const id of acceptedHere) if (!ids.has(id) && !state.pending[id]) acceptedHere.delete(id);
    for (const id of declinedHere) if (!ids.has(id)) declinedHere.delete(id);
  }

  function makeNotice(kind: InvitationNoticeKind, item: IncomingChatInvitation): InvitationNotice {
    return {
      kind,
      inviteId: item.inviteId,
      userId: item.from.userId,
      name: item.from.name,
      error: null,
      pending: false,
    };
  }

  let noticeTimer: TimerHandle | undefined;
  function armNotice(): void {
    if (noticeTimer !== undefined) clearTimer(noticeTimer);
    noticeTimer = setTimer(() => {
      noticeTimer = undefined;
      const current = state.notice;
      if (current && !current.pending && !current.error) set({ notice: null });
    }, INVITATION_NOTICE_MS);
  }

  const acceptedHere = new Set<string>();
  const declinedHere = new Set<string>();

  async function accept(inviteId: string): Promise<void> {
    const item = sender(inviteId);
    if (!item || state.pending[inviteId]) return;
    const mine = generation;
    set({ pending: { ...state.pending, [inviteId]: "accept" }, errors: without(state.errors, inviteId) });
    acceptedHere.add(inviteId);
    try {
      const { serverId } = await env.port.accept({ inviteId });
      if (mine !== generation) return;
      set({
        invitations: state.invitations.filter((entry) => entry.inviteId !== inviteId),
        pending: without(state.pending, inviteId),
      });
      stopSeen(inviteId);
      if (item.kind === "server" && env.openServer) env.openServer(serverId);
      else env.openChat(serverId, item.from.name?.trim() || null);
    } catch (error) {
      if (mine !== generation) return;
      acceptedHere.delete(inviteId);
      if (errorHasCode(error, "invite_invalid")) {
        hidden.add(inviteId);
        stopSeen(inviteId);
        set({
          invitations: state.invitations.filter((entry) => entry.inviteId !== inviteId),
          pending: without(state.pending, inviteId),
          notice: makeNotice("invalid", item),
        });
        armNotice();
        void refresh();
        return;
      }
      const stillThere = sender(inviteId);
      if (!stillThere) {
        set({ pending: without(state.pending, inviteId), notice: makeNotice("takenBack", item) });
        armNotice();
        return;
      }
      set({
        pending: without(state.pending, inviteId),
        errors: { ...state.errors, [inviteId]: env.errorText(error, "accept", item.from.name) },
      });
      void refresh();
    }
  }

  async function decline(inviteId: string): Promise<void> {
    const item = sender(inviteId);
    if (!item || state.pending[inviteId]) return;
    const mine = generation;
    declinedHere.add(inviteId);
    hidden.add(inviteId);
    stopSeen(inviteId);
    set({
      invitations: state.invitations.filter((entry) => entry.inviteId !== inviteId),
      errors: without(state.errors, inviteId),
      notice: makeNotice("declined", item),
    });
    armNotice();
    try {
      await env.port.decline({ inviteId, block: false });
    } catch (error) {
      if (mine !== generation) return;
      hidden.delete(inviteId);
      declinedHere.delete(inviteId);
      set({
        invitations: newestFirst([...state.invitations, item]),
        errors: { ...state.errors, [inviteId]: env.errorText(error, "decline", item.from.name) },
        notice: state.notice?.inviteId === inviteId ? null : state.notice,
      });
    }
  }

  async function block(): Promise<void> {
    const notice = state.notice;
    if (!notice || notice.kind !== "declined" || notice.pending) return;
    const mine = generation;
    set({ notice: { ...notice, pending: true, error: null } });
    try {
      await env.port.decline({ inviteId: notice.inviteId, block: true });
      if (mine !== generation) return;
      set({ notice: { ...notice, kind: "blocked", pending: false, error: null } });
      armNotice();
    } catch (error) {
      if (mine !== generation) return;
      set({ notice: { ...notice, pending: false, error: env.errorText(error, "block", notice.name) } });
    }
  }

  function dismissNotice(): void {
    if (state.notice) set({ notice: null });
  }

  function startSeen(id: string): void {
    if (seenSent.has(id) || seenTimers.has(id)) return;
    seenTimers.set(
      id,
      setTimer(() => {
        seenTimers.delete(id);
        if (!seenWanted.has(id) || seenSent.has(id)) return;
        seenSent.add(id);
        void env.port.seen({ inviteIds: [id] }).catch(() => seenSent.delete(id));
      }, INVITATION_SEEN_DELAY_MS),
    );
  }

  function stopSeen(id: string): void {
    seenWanted.delete(id);
    const handle = seenTimers.get(id);
    if (handle !== undefined) clearTimer(handle);
    seenTimers.delete(id);
  }

  function setVisible(ids: readonly string[]): void {
    const next = new Set(ids);
    for (const id of [...seenWanted]) if (!next.has(id)) stopSeen(id);
    for (const id of next) {
      seenWanted.add(id);
      startSeen(id);
    }
  }

  function reset(): void {
    generation += 1;
    reading = false;
    readAgain = false;
    hidden = new Set();
    acceptedHere.clear();
    declinedHere.clear();
    if (noticeTimer !== undefined) clearTimer(noticeTimer);
    noticeTimer = undefined;
    for (const id of [...seenTimers.keys()]) stopSeen(id);
    seenWanted.clear();
    seenSent.clear();
    set({ ...EMPTY });
  }

  return {
    snapshot: () => state,
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    refresh,
    accept,
    decline,
    block,
    dismissNotice,
    setVisible,
    reset,
  };
}

export type InvitationsStore = ReturnType<typeof createInvitationsStore>;
