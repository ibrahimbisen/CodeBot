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

interface ChannelInvitesState {
  lists: Record<string, ChannelInvite[]>;
  links: Record<string, string>;
  guests: Record<string, ChatGuest[]>;
  access: Record<string, GuestAccess>;
  shared: { channelId: string; failed: FailedInvite[] } | null;
}

type InviteResult = { ok: true; answer?: ChannelGuests } | { ok: false; message: string };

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
    links: {},
    guests: {},
    access: {},
    shared: null,
  });

  async function call(input: ChannelGuestsInput): Promise<InviteResult> {
    const text = currentText();
    const fallback = text.t("channel.group.invite.failed");
    const api = env.api();
    if (!api) return { ok: false, message: fallback };
    if (!env.hostReady()) {
      return { ok: false, message: text.t("error.chat.guestHostUpdate", { computer: env.hostName() }) };
    }
    const account = env.scopeKey();
    try {
      const answer = await api.guests(input);
      if (!env.current() || account !== env.scopeKey()) return { ok: true, answer };
      setState((draft) => {
        draft.lists[input.channelId] = answer.invites.map(({ inviteUrl: _link, ...invite }) => invite);
        draft.guests[input.channelId] = answer.guests;
        draft.access[input.channelId] = {
          mayAskAgents: answer.mayAskAgents,
          canManage: answer.canManage,
          canSetAgents: answer.canSetAgents,
        };
        for (const invite of answer.invites) if (invite.inviteUrl) draft.links[invite.inviteId] = invite.inviteUrl;
      });
      return { ok: true, answer };
    } catch (error) {
      return { ok: false, message: currentText().errorDetails(error, fallback).message };
    }
  }

  async function add(channelId: string, emails: readonly string[], showEarlier: boolean): Promise<FailedInvite[]> {
    const failed: FailedInvite[] = [];
    for (const email of emails) {
      const result = await call({ channelId, action: "invite", email, showEarlier });
      if (!result.ok) failed.push({ email, message: result.message });
    }
    return failed;
  }

  return {
    supported: () => env.api() !== undefined,
    list: (channelId: string): readonly ChannelInvite[] => state.lists[channelId] ?? [],
    guests: (channelId: string): readonly ChatGuest[] => state.guests[channelId] ?? [],
    access: (channelId: string): GuestAccess => state.access[channelId] ?? DEFAULT_ACCESS,
    setAgents: (channelId: string, mayAskAgents: boolean) => call({ channelId, action: "set-agents", mayAskAgents }),
    removeGuest: (channelId: string, memberId: string) => call({ channelId, action: "remove", memberId }),
    link: (inviteId: string): string | null => state.links[inviteId] ?? null,
    shared: () => state.shared,
    load: (channelId: string) => call({ channelId, action: "list" }),
    cancel: (channelId: string, inviteId: string) => call({ channelId, action: "cancel", inviteId }),
    add,
    addToNewChat: async (channelId: string, emails: readonly string[]) => {
      const failed = await add(channelId, emails, false);
      if (!env.current()) return;
      setState((draft) => {
        draft.shared = { channelId, failed };
      });
    },
    closeShared: () =>
      setState((draft) => {
        draft.shared = null;
      }),
    changed: (channelId: string) => {
      if (state.lists[channelId] && env.api()) void call({ channelId, action: "list" });
    },
  };
}
