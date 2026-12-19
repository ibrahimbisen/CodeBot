import type {
  ChannelInvitation,
  ChannelInvitations,
  ChannelInvitationsInput,
  ChatInvitationDelivery,
  ChatInvitationState,
} from "@codebot/contracts/chat-invitations";
import type { ChannelGuests, ChannelGuestsInput, ChannelInvite, ChatGuest } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import type { GroupChatApi } from "./group-chat-port";

export interface FailedInvite {
  email: string;
  message: string;
}

export interface GuestAccess {
  mayAskAgents: boolean;
  canManage: boolean;
  canSetAgents: boolean;
}

export interface InviteEntry {
  inviteId: string;
  email: string;
  name: string | null;
  userId: string | null;
  state: ChatInvitationState;
  stateAt: number;
  delivery: ChatInvitationDelivery;
  expired: boolean;
  expiresAt: string;
  showEarlier: boolean;
}

export type InviteTarget = { userId: string | null; email: string; name?: string | null };

export type InviteMode = "new" | "old";

export interface InviteSent {
  ok: true;
  inviteId: string | null;
  addedMemberId: string | null;
  entry: InviteEntry | null;
}

interface ChannelInvitesState {
  lists: Record<string, InviteEntry[]>;
  modes: Record<string, InviteMode>;
  links: Record<string, string>;
  guests: Record<string, ChatGuest[]>;
  access: Record<string, GuestAccess>;
  shared: { channelId: string; failed: FailedInvite[] } | null;
}

type InviteResult = { ok: true; answer?: ChannelGuests } | { ok: false; message: string };

const OPEN_STATES: readonly ChatInvitationState[] = ["sent", "delivered", "seen"];

export function isOpenInvite(entry: InviteEntry): boolean {
  return !entry.expired && OPEN_STATES.includes(entry.state);
}

function fromOld(invite: ChannelInvite): InviteEntry {
  return {
    inviteId: invite.inviteId,
    email: invite.email,
    name: null,
    userId: null,
    state: invite.expired ? "expired" : "sent",
    stateAt: Date.now(),
    delivery: "link",
    expired: invite.expired,
    expiresAt: invite.expiresAt,
    showEarlier: invite.showEarlier,
  };
}

function fromNew(invite: ChannelInvitation): InviteEntry {
  return {
    inviteId: invite.inviteId,
    email: invite.email,
    name: invite.name ?? null,
    userId: invite.userId ?? null,
    state: invite.state,
    stateAt: invite.stateAt,
    delivery: invite.delivery,
    expired: invite.expired || invite.state === "expired",
    expiresAt: invite.expiresAt,
    showEarlier: invite.showEarlier,
  };
}

const DEFAULT_ACCESS: GuestAccess = { mayAskAgents: false, canManage: true, canSetAgents: false };

export function createChannelInvites(env: {
  api: () => GroupChatApi | undefined;
  current: () => boolean;
  scopeKey: () => string;
  hostReady: () => boolean;
  hostName: () => string;
}) {
  const [state, setState] = createStore<ChannelInvitesState>({
    lists: {},
    modes: {},
    links: {},
    guests: {},
    access: {},
    shared: null,
  });

  function applyGuests(channelId: string, answer: ChannelGuests, withInvites: boolean): void {
    setState((draft) => {
      if (withInvites) draft.lists[channelId] = answer.invites.map(fromOld);
      draft.guests[channelId] = answer.guests;
      draft.access[channelId] = {
        mayAskAgents: answer.mayAskAgents,
        canManage: answer.canManage,
        canSetAgents: answer.canSetAgents,
      };
      for (const invite of answer.invites) if (invite.inviteUrl) draft.links[invite.inviteId] = invite.inviteUrl;
    });
  }

  function applyInvitations(channelId: string, answer: ChannelInvitations): void {
    setState((draft) => {
      draft.modes[channelId] = "new";
      draft.lists[channelId] = answer.invites.map(fromNew);
      draft.guests[channelId] = answer.guests;
      draft.access[channelId] = {
        mayAskAgents: answer.mayAskAgents,
        canManage: answer.canManage,
        canSetAgents: answer.canSetAgents,
      };
      for (const invite of answer.invites) if (invite.inviteUrl) draft.links[invite.inviteId] = invite.inviteUrl;
    });
  }

  function guard(): { api: GroupChatApi; account: string } | { message: string } {
    const text = currentText();
    const api = env.api();
    if (!api) return { message: text.t("channel.group.invite.failed") };
    if (!env.hostReady()) return { message: text.t("error.chat.guestHostUpdate", { computer: env.hostName() }) };
    return { api, account: env.scopeKey() };
  }

  async function call(input: ChannelGuestsInput): Promise<InviteResult> {
    const ready = guard();
    if ("message" in ready) return { ok: false, message: ready.message };
    try {
      const answer = await ready.api.guests(input);
      if (!env.current() || ready.account !== env.scopeKey()) return { ok: true, answer };
      applyGuests(input.channelId, answer, state.modes[input.channelId] !== "new");
      return { ok: true, answer };
    } catch (error) {
      return {
        ok: false,
        message: currentText().errorDetails(error, currentText().t("channel.group.invite.failed")).message,
      };
    }
  }

  function inviteErrorText(error: unknown, name: string): string {
    const text = currentText();
    const raw = `${typeof error === "object" && error !== null && "code" in error ? String(error.code) : ""} ${
      error instanceof Error ? error.message : ""
    }`;
    if (raw.includes("invite_limit_reached")) return text.t("chat-invitations.add.limit");
    if (raw.includes("invite_declined")) {
      return text.t("chat-invitations.add.declined", { name });
    }
    if (raw.includes("rate_limited")) return text.t("chat-invitations.add.limit");
    return text.errorDetails(error, text.t("chat-invitations.add.failed")).message;
  }

  async function callNew(
    input: ChannelInvitationsInput,
    name = "",
  ): Promise<{ ok: true; answer: ChannelInvitations } | { ok: false; message: string }> {
    const ready = guard();
    if ("message" in ready) return { ok: false, message: ready.message };
    const send = ready.api.invitations;
    if (!send) return { ok: false, message: currentText().t("chat-invitations.add.failed") };
    try {
      const answer = await send(input);
      if (env.current() && ready.account === env.scopeKey()) applyInvitations(input.channelId, answer);
      return { ok: true, answer };
    } catch (error) {
      return { ok: false, message: inviteErrorText(error, name) };
    }
  }

  async function load(channelId: string, probe = true): Promise<InviteResult> {
    const current = state.modes[channelId];
    if (env.api()?.invitations !== undefined && (probe || current === "new")) {
      const answer = await callNew({ channelId, action: "list" });
      if (answer.ok) return { ok: true };
      if (current === "new") return answer;
    }
    setState((draft) => {
      draft.modes[channelId] = "old";
    });
    return call({ channelId, action: "list" });
  }

  const entryFor = (channelId: string, email: string, inviteId?: string | undefined): InviteEntry | null =>
    (state.lists[channelId] ?? []).find((entry) => (inviteId ? entry.inviteId === inviteId : entry.email === email)) ??
    null;

  async function invite(
    channelId: string,
    target: InviteTarget,
    showEarlier: boolean,
  ): Promise<InviteSent | { ok: false; message: string }> {
    if (state.modes[channelId] === undefined) await load(channelId);
    if (state.modes[channelId] === "new") {
      const answer = await callNew(
        target.userId
          ? { channelId, action: "invite", userId: target.userId, showEarlier }
          : { channelId, action: "invite", email: target.email, showEarlier },
        target.name ?? target.email,
      );
      if (!answer.ok) return answer;
      const inviteId = answer.answer.sentInviteId ?? null;
      return {
        ok: true,
        inviteId,
        addedMemberId: answer.answer.addedMemberId ?? null,
        entry:
          inviteId || !answer.answer.addedMemberId ? entryFor(channelId, target.email, inviteId ?? undefined) : null,
      };
    }
    const result = await call({ channelId, action: "invite", email: target.email, showEarlier });
    if (!result.ok) return result;
    return {
      ok: true,
      inviteId: null,
      addedMemberId: result.answer?.addedMemberId ?? null,
      entry: entryFor(channelId, target.email),
    };
  }

  async function cancel(channelId: string, inviteId: string): Promise<InviteResult> {
    if (state.modes[channelId] === "new") {
      const answer = await callNew({ channelId, action: "cancel", inviteId });
      return answer.ok ? { ok: true } : answer;
    }
    return call({ channelId, action: "cancel", inviteId });
  }

  async function add(
    channelId: string,
    targets: readonly InviteTarget[],
    showEarlier: boolean,
  ): Promise<FailedInvite[]> {
    const failed: FailedInvite[] = [];
    for (const target of targets) {
      const result = await invite(channelId, target, showEarlier);
      if (!result.ok) failed.push({ email: target.email, message: result.message });
    }
    return failed;
  }

  return {
    supported: () => env.api() !== undefined,
    mode: (channelId: string): InviteMode | undefined => state.modes[channelId],
    list: (channelId: string): readonly InviteEntry[] => state.lists[channelId] ?? [],
    guests: (channelId: string): readonly ChatGuest[] => state.guests[channelId] ?? [],
    access: (channelId: string): GuestAccess => state.access[channelId] ?? DEFAULT_ACCESS,
    setAgents: (channelId: string, mayAskAgents: boolean) => call({ channelId, action: "set-agents", mayAskAgents }),
    removeGuest: (channelId: string, memberId: string) => call({ channelId, action: "remove", memberId }),
    link: (inviteId: string): string | null => state.links[inviteId] ?? null,
    shared: () => state.shared,
    load,
    invite,
    cancel,
    add,
    addToNewChat: async (channelId: string, targets: readonly InviteTarget[]) => {
      await load(channelId);
      const failed = await add(channelId, targets, false);
      if (!env.current()) return;
      const needsLink =
        state.modes[channelId] !== "new" ||
        targets.some((target) =>
          (state.lists[channelId] ?? []).some((entry) => entry.email === target.email && entry.delivery === "link"),
        );
      if (failed.length === 0 && !needsLink) return;
      setState((draft) => {
        draft.shared = { channelId, failed };
      });
    },
    closeShared: () =>
      setState((draft) => {
        draft.shared = null;
      }),
    changed: (channelId: string) => {
      if (state.lists[channelId] && env.api()) void load(channelId, false);
    },
  };
}
