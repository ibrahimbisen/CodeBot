import type { AvatarHue, ChannelIcon, ChannelIconName, ChannelMember } from "@codebot/contracts/ipc";
import { avatarHueSwatch } from "@codebot/ui/bloub-avatar";
import { createMemo, createSignal, For, Show } from "solid-js";
import type { ComposerAgent } from "../../data";
import { UsersRound } from "../../icons";
import { AgentAvatar } from "../agents/AgentAvatar";
import { CHANNEL_ICONS, knownChannelIcon } from "./channel-icons";
import { PersonAvatar, type PersonProfile } from "./PersonAvatar";

const ROW_LIMIT = 3;
const CLUSTER_CELLS = 4;

export interface ChannelFace {
  memberId: string;
}

interface ChannelAvatarProps {
  members: ChannelMember[];
  people?: readonly ChannelFace[] | undefined;
  profiles?: readonly PersonProfile[] | undefined;
  agents: readonly ComposerAgent[];
  layout?: "row" | "cluster";
  icon?: ChannelIcon | null | undefined;
  imageUrl?: string | null | undefined;
}

export function ChannelAvatar(props: ChannelAvatarProps) {
  const [failedUrl, setFailedUrl] = createSignal<string | null>(null);
  const imageUrl = () => (props.imageUrl && props.imageUrl !== failedUrl() ? props.imageUrl : null);
  const icon = () => knownChannelIcon(props.icon);
  const hasPicture = () => Boolean(imageUrl() || icon());
  return (
    <Show when={hasPicture()} fallback={<MemberFaces {...props} />}>
      <span
        class={["channel-avatar", "channel-avatar-picture", { "channel-avatar-cluster": props.layout === "cluster" }]}
        aria-hidden="true"
      >
        <Show when={imageUrl()} fallback={<Show when={icon()}>{(choice) => <ChannelIconTile {...choice()} />}</Show>}>
          {(url) => (
            <img
              class="channel-picture channel-picture-image"
              src={url()}
              alt=""
              draggable={false}
              onError={() => setFailedUrl(url())}
            />
          )}
        </Show>
      </span>
    </Show>
  );
}

export function ChannelIconTile(props: { name: ChannelIconName; hue: AvatarHue }) {
  return (
    <span class="channel-picture" style={{ "--channel-picture-hue": avatarHueSwatch(props.hue) }} aria-hidden="true">
      <Show when={props.name} keyed>
        {(name) => {
          const Glyph = CHANNEL_ICONS[name].component;
          return <Glyph aria-hidden="true" />;
        }}
      </Show>
    </span>
  );
}

type Face = { key: string; agent: ChannelMember } | { key: string; person: ChannelFace };

function MemberFaces(props: ChannelAvatarProps) {
  const agentFor = (member: ChannelMember) => props.agents.find((agent) => agent.id === member.agentId);
  const profileFor = (memberId: string): PersonProfile =>
    props.profiles?.find((profile) => profile.memberId === memberId) ?? { memberId };
  const faces = createMemo((): Face[] => {
    const seen = new Set<string>();
    const people = (props.people ?? []).flatMap((person): Face[] =>
      seen.has(`p:${person.memberId}`) || !seen.add(`p:${person.memberId}`)
        ? []
        : [{ key: `p:${person.memberId}`, person }],
    );
    const agents = props.members.flatMap((agent): Face[] =>
      seen.has(`a:${agent.agentId}`) || !seen.add(`a:${agent.agentId}`) ? [] : [{ key: `a:${agent.agentId}`, agent }],
    );
    return [...people, ...agents];
  });
  const cluster = () => props.layout === "cluster";
  const shown = () => {
    if (!cluster()) return faces().slice(0, ROW_LIMIT);
    if (faces().length <= CLUSTER_CELLS) return faces();
    const countWithThreeFaces = faces().length - (CLUSTER_CELLS - 1);
    return faces().slice(0, countWithThreeFaces >= 10 ? CLUSTER_CELLS - 2 : CLUSTER_CELLS - 1);
  };
  const hidden = () => faces().length - shown().length;
  return (
    <span class={["channel-avatar", { "channel-avatar-cluster": cluster() }]} aria-hidden="true">
      <Show when={faces().length} fallback={<UsersRound />}>
        <For each={shown()} keyed={(face) => face.key}>
          {(face) => {
            const current = face();
            if ("person" in current) return <PersonAvatar person={profileFor(current.person.memberId)} />;
            const agent = createMemo(() => agentFor(current.agent));
            return <AgentAvatar agent={agent()} seed={agent()?.avatarSeed ?? current.agent.agentId} />;
          }}
        </For>
        <Show when={cluster() && hidden() > 0}>
          <span class="channel-avatar-count">+{hidden()}</span>
        </Show>
      </Show>
    </span>
  );
}
