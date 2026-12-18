import type { ChannelInvite, ChannelInvitesInput } from "@codebot/contracts/ipc";
import { currentText } from "@codebot/ui/text";
import { createStore } from "solid-js";
import type { GroupChatApi } from "./group-chat-port";

export interface FailedInvite {
  email: string;
  message: string;
}

interface ChannelInvitesState {
  lists: Record<string, ChannelInvite[]>;
  links: Record<string, string>;
  shared: { channelId: string; failed: FailedInvite[] } | null;
}

type InviteResult = { ok: true } | { ok: false; message: string };

export function createChannelInvites(env: {
  api: () => GroupChatApi | undefined;
  current: () => boolean;
  scopeKey: () => string;
}) {
  const [state, setState] = createStore<ChannelInvitesState>({ lists: {}, links: {}, shared: null });

  async function call(input: ChannelInvitesInput): Promise<InviteResult> {
    const fallback = currentText().t("channel.group.invite.failed");
    const api = env.api();
    if (!api) return { ok: false, message: fallback };
    const account = env.scopeKey();
    try {
      const { invites } = await api.invites(input);
      if (!env.current() || account !== env.scopeKey()) return { ok: true };
      setState((draft) => {
        draft.lists[input.channelId] = invites.map(({ inviteUrl: _link, ...invite }) => invite);
        for (const invite of invites) if (invite.inviteUrl) draft.links[invite.inviteId] = invite.inviteUrl;
      });
      return { ok: true };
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
