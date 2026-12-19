import type {
  ChatInvitationState,
  SentChatInvitation,
  ServerInvitationInput,
  ServerInvitationRole,
  ServerInvitations,
} from "@codebot/contracts/chat-invitations";
import type { AppFormat, AppTranslate } from "@codebot/i18n";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import type { RowState } from "../channels/GroupPeoplePicker";
import type { InviteRow } from "../people/invitable-people";
import { whenPhrase } from "../people/invite-time";

/** What the window needs of the app: one call for the list and for a new invitation. */
export interface ServerAppInviteApi {
  server: (input: ServerInvitationInput) => Promise<ServerInvitations>;
}

const OPEN_STATES: readonly ChatInvitationState[] = ["sent", "delivered", "seen"];
const IDLE: RowState = { phase: "idle", link: null, error: null, note: null };

export function isOpenServerInvitation(entry: SentChatInvitation, now: number): boolean {
  return OPEN_STATES.includes(entry.state) && entry.expiresAt > now;
}

export interface ServerAppInviteEnv {
  api: () => ServerAppInviteApi | undefined;
  serverId: () => string | null;
  /** Cancels an invitation. It is the same call as the revoke of a link invitation. */
  revoke: (inviteId: string) => Promise<void>;
  now?: () => number;
}

interface State {
  serverId: string | null;
  /** `undefined`: not known yet. `false`: the service or the server is too old, so only the link works. */
  supported: boolean | undefined;
  list: SentChatInvitation[];
  rows: Record<string, RowState & { inviteId: string | null }>;
  links: Record<string, string>;
  error: string | null;
}

function failureText(error: unknown, name: string): string {
  const text = currentText();
  const raw = `${typeof error === "object" && error !== null && "code" in error ? String(error.code) : ""} ${
    error instanceof Error ? error.message : ""
  } ${typeof error === "object" && error !== null && "reference" in error ? String(error.reference) : ""}`;
  if (raw.includes("invite_limit_reached") || raw.includes("rate_limited")) return text.t("chat-invitations.add.limit");
  if (raw.includes("invite_declined")) return text.t("chat-invitations.add.declined", { name });
  if (raw.includes("already_joined")) return text.t("chat-invitations.server.alreadyIn");
  return text.errorDetails(error, text.t("chat-invitations.server.failed")).message;
}

export function createServerAppInvites(env: ServerAppInviteEnv) {
  const now = env.now ?? Date.now;
  const [state, setState] = createStore<State>({
    serverId: null,
    supported: undefined,
    list: [],
    rows: {},
    links: {},
    error: null,
  });
  let generation = 0;

  function begin(): { id: string; mine: number } | null {
    const id = env.serverId();
    if (id === null) return null;
    if (state.serverId !== id) {
      generation += 1;
      setState((draft) => {
        Object.assign(draft, { serverId: id, supported: undefined, list: [], rows: {}, links: {}, error: null });
      });
    }
    return { id, mine: generation };
  }

  function apply(answer: ServerInvitations): void {
    setState((draft) => {
      draft.supported = answer.supported;
      draft.list = answer.invitations;
      if (answer.sent && answer.inviteUrl) draft.links[answer.sent.inviteId] = answer.inviteUrl;
    });
  }

  async function load(): Promise<void> {
    const api = env.api();
    const at = begin();
    if (!api || !at) {
      setState((draft) => {
        draft.supported = false;
      });
      return;
    }
    try {
      const answer = await api.server({ serverId: at.id, action: "list" });
      if (at.mine === generation) apply(answer);
    } catch {
      if (at.mine === generation && state.supported === undefined) {
        setState((draft) => {
          draft.supported = false;
        });
      }
    }
  }

  function openFor(row: InviteRow): SentChatInvitation | undefined {
    const email = row.email?.toLowerCase();
    return state.list.find(
      (entry) =>
        isOpenServerInvitation(entry, now()) &&
        ((row.userId !== null && entry.userId === row.userId) || (email && entry.email.toLowerCase() === email)),
    );
  }

  function stateOf(row: InviteRow): RowState {
    const held = state.rows[row.key];
    if (held) return held;
    const open = openFor(row);
    if (!open) return IDLE;
    return { phase: "invited", link: state.links[open.inviteId] ?? null, error: null, note: null };
  }

  async function invite(row: InviteRow, role: ServerInvitationRole): Promise<boolean> {
    const api = env.api();
    const at = begin();
    if (!api || !at || row.kind === "member") return false;
    const input: ServerInvitationInput = row.userId
      ? { serverId: at.id, action: "invite", role, userId: row.userId }
      : { serverId: at.id, action: "invite", role, email: row.email ?? "" };
    setState((draft) => {
      draft.rows[row.key] = { phase: "sending", link: null, error: null, note: null, inviteId: null };
    });
    try {
      const answer = await api.server(input);
      if (at.mine !== generation) return false;
      apply(answer);
      const sent = answer.sent;
      const link = sent && sent.delivery !== "app" ? (answer.inviteUrl ?? null) : null;
      setState((draft) => {
        draft.rows[row.key] = {
          phase: "invited",
          link,
          error: null,
          note: link ? currentText().t("chat-invitations.server.sendLink") : null,
          inviteId: sent?.inviteId ?? null,
        };
      });
      return true;
    } catch (error) {
      if (at.mine !== generation) return false;
      setState((draft) => {
        draft.rows[row.key] = {
          phase: "idle",
          link: null,
          error: failureText(error, row.name),
          note: null,
          inviteId: null,
        };
      });
      return false;
    }
  }

  async function cancel(inviteId: string): Promise<boolean> {
    const at = begin();
    if (!at) return false;
    try {
      await env.revoke(inviteId);
    } catch (error) {
      if (at.mine === generation) {
        setState((draft) => {
          draft.error = currentText().errorDetails(error, currentText().t("chat-invitations.server.failed")).message;
        });
      }
      return false;
    }
    if (at.mine !== generation) return false;
    setState((draft) => {
      draft.error = null;
      for (const key of Object.keys(draft.rows)) if (draft.rows[key]?.inviteId === inviteId) delete draft.rows[key];
      draft.list = draft.list.filter((entry) => entry.inviteId !== inviteId);
    });
    await load();
    return true;
  }

  async function undo(row: InviteRow): Promise<void> {
    const inviteId = state.rows[row.key]?.inviteId ?? openFor(row)?.inviteId;
    if (!inviteId) return;
    await cancel(inviteId);
    setState((draft) => {
      delete draft.rows[row.key];
    });
  }

  return {
    supported: (): boolean | undefined => state.supported,
    list: (): readonly SentChatInvitation[] => state.list,
    error: (): string | null => state.error,
    link: (inviteId: string): string | null => state.links[inviteId] ?? null,
    stateOf,
    load,
    invite,
    cancel,
    undo,
  };
}

export type ServerAppInvites = ReturnType<typeof createServerAppInvites>;

export interface ServerInviteStateView {
  text: string;
  open: boolean;
  again: boolean;
}

/** The line that the owner reads for one invitation: the state and when it changed. */
export function serverInviteStateView(
  entry: SentChatInvitation,
  now: number,
  t: AppTranslate,
  format: AppFormat,
): ServerInviteStateView {
  const time = (at: number, withTime = false) => whenPhrase(at, now, t, format, withTime);
  if (entry.state === "joined") {
    return { text: t("chat-invitations.server.accepted", { time: time(entry.stateAt) }), open: false, again: false };
  }
  if (entry.state === "declined") {
    return { text: t("chat-invitations.server.declined", { time: time(entry.stateAt) }), open: false, again: true };
  }
  if (entry.state === "expired" || entry.expiresAt <= now) {
    return { text: t("chat-invitations.server.expired"), open: false, again: true };
  }
  if (entry.state === "seen") {
    return { text: t("chat-invitations.server.seen", { time: time(entry.stateAt, true) }), open: true, again: false };
  }
  if (entry.delivery === "link") {
    return { text: t("chat-invitations.server.sendLink"), open: true, again: false };
  }
  return {
    text: t("chat-invitations.server.invited", { time: time(entry.createdAt, true) }),
    open: true,
    again: false,
  };
}
