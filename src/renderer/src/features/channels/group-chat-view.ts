import type { ChannelPage } from "@codebot/contracts/ipc";
import type { GroupPerson } from "@codebot/ui/features/channels/GroupChatParts";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal } from "solid-js";
import { useChannels } from "./channels-context";

export interface GroupChatViewEnvironment {
  channelId: string;
  page: () => ChannelPage | null;
  hostOffline: () => boolean;
}

export function createGroupChatView(env: GroupChatViewEnvironment) {
  const channels = useChannels();
  const { t } = useText();
  const [askAgents, setAskAgents] = createSignal(false);
  const self = () => channels.selfMemberId();
  const isGroup = () => channels.groupChatSupported() && (env.page()?.channel.people?.length ?? 0) > 0;
  const known = createMemo(
    () =>
      new Map(
        [...channels.people(), ...channels.invites.guests(env.channelId)].map((person) => [person.memberId, person]),
      ),
  );
  const nameOf = (memberId: string): string => {
    if (memberId === self()) return t("channel.group.you");
    const listed = known().get(memberId)?.name;
    if (listed) return listed;
    const authored = env.page()?.messages.find((entry) => entry.author.id === memberId);
    return authored?.author.name || t("chat.message.memberFallback");
  };
  const people = createMemo((): GroupPerson[] =>
    (env.page()?.channel.people ?? []).map((person) => ({
      memberId: person.memberId,
      name: nameOf(person.memberId),
      avatarName: known().get(person.memberId)?.name,
      avatarUrl: known().get(person.memberId)?.avatarUrl,
    })),
  );
  const others = createMemo(() => people().filter((person) => person.memberId !== self()));
  const typingNames = () =>
    channels
      .typingMemberIds(env.channelId)
      .filter((memberId) => memberId !== self())
      .map(nameOf);
  return {
    isGroup,
    people,
    others,
    nameOf,
    typingNames,
    askAgents,
    setAskAgents,
    offline: () => isGroup() && env.hostOffline(),
    hasAgents: () => (env.page()?.channel.members.length ?? 0) > 0,
  };
}

export type GroupChatView = ReturnType<typeof createGroupChatView>;
