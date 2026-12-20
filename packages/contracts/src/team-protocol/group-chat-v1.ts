import {
  CHANNEL_AGENT_STATE_LIMIT,
  CHANNEL_AGENT_STATE_REASON_LIMIT,
  CHANNEL_AGENT_STATES,
  CHANNEL_AGENTS_ANSWER_MODES,
  CHANNEL_MENTION_LIMIT,
  CHANNEL_PEOPLE_LIMIT,
  CHANNEL_TALK_MODES,
} from "../ipc-chat-channels";
import { isDynamicRecord, isString } from "../runtime-values";
import {
  type AdminDecoder,
  adminRoute,
  boolean,
  count,
  empty,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";
import { CHANNEL_ROUTES } from "./channels-v1";
import type { TeamProtocolV2Json } from "./webrtc-framing";

export const GROUP_CHAT_CAPABILITY = "group-chat-v1";

export const GROUP_CHAT_ROUTES = {
  setPeople: "/v1/channels/people/set",
  typing: "/v1/channels/typing",
  people: "/v1/team/people",
} as const;

export const GROUP_CHAT_PUSH_KIND = "chat-message";
export const GROUP_CHAT_TYPING_TIMEOUT_MS = 5_000;
export const GROUP_CHAT_PEOPLE_LIST_LIMIT = 1_000;

const since: AdminDecoder = (value) => {
  if (value === "start") return value;
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new Error("Invalid chat position.");
  return value;
};
const person = fields({ memberId: identifier }, { since });
const people: AdminDecoder = (value) => {
  const decoded = list(person, CHANNEL_PEOPLE_LIMIT)(value);
  if (!Array.isArray(decoded)) throw new Error("Invalid chat people.");
  const ids = decoded.map((item) => (isDynamicRecord(item) ? item.memberId : null));
  if (new Set(ids).size !== ids.length) throw new Error("Duplicate chat person.");
  return decoded;
};
const talk = oneOf(...CHANNEL_TALK_MODES);
const agentsAnswer = oneOf(...CHANNEL_AGENTS_ANSWER_MODES);
const mentions: AdminDecoder = (value) => {
  const decoded = list(identifier, CHANNEL_MENTION_LIMIT)(value);
  if (!Array.isArray(decoded) || new Set(decoded).size !== decoded.length) throw new Error("Duplicate mention.");
  return decoded;
};
const agentStates = list(
  fields(
    { taskId: identifier, agentId: identifier, name: string(200), state: oneOf(...CHANNEL_AGENT_STATES) },
    { reason: nullable(string(CHANNEL_AGENT_STATE_REASON_LIMIT)), retry: boolean, stop: boolean },
  ),
  CHANNEL_AGENT_STATE_LIMIT,
);
export const GROUP_CHAT_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    GROUP_CHAT_ROUTES.setPeople,
    adminRoute(
      fields({ channelId: identifier, revision: count, people: list(person, CHANNEL_PEOPLE_LIMIT) }, { talk }),
      fields({ channelId: identifier, revision: count }),
    ),
  ],
  [GROUP_CHAT_ROUTES.typing, adminRoute(fields({ channelId: identifier, typing: boolean }), empty)],
  [
    GROUP_CHAT_ROUTES.people,
    adminRoute(
      empty,
      fields({
        people: list(
          fields({ memberId: identifier, name: string(120) }, { avatarUrl: nullable(string(2048)) }),
          GROUP_CHAT_PEOPLE_LIST_LIMIT,
        ),
      }),
    ),
  ],
]);

type Json = { [key: string]: TeamProtocolV2Json };

function pathname(path: string): string {
  return new URL(path, "http://codebot.invalid").pathname;
}

function present(source: unknown, keys: readonly string[]): Json {
  if (!isDynamicRecord(source)) return {};
  const result: Json = {};
  const decoders: Record<string, AdminDecoder> = { people, talk, projectId: identifier, agentsAnswer };
  for (const key of keys) {
    const decode = decoders[key];
    if (decode && source[key] !== undefined) result[key] = decode(source[key]);
  }
  return result;
}

function storedPeople(source: unknown): Json {
  const result = present(source, ["people"]);
  if (Array.isArray(result.people) && result.people.some((item) => isDynamicRecord(item) && item.since === undefined))
    throw new Error("A stored chat person has no position.");
  return result;
}

function withFields(projected: TeamProtocolV2Json, extra: Json): TeamProtocolV2Json {
  return isDynamicRecord(projected) ? { ...projected, ...extra } : projected;
}

function withChannel(projected: TeamProtocolV2Json, source: unknown): TeamProtocolV2Json {
  if (!isDynamicRecord(source)) return projected;
  return withFields(projected, { ...storedPeople(source), ...present(source, ["talk", "projectId", "agentsAnswer"]) });
}

export function withChannelDraftGroupChat(
  path: string,
  projected: TeamProtocolV2Json,
  source: unknown,
): TeamProtocolV2Json {
  if (pathname(path) !== CHANNEL_ROUTES.command || !isDynamicRecord(projected) || !isDynamicRecord(source))
    return projected;
  if (projected.type === "save") {
    if (!isDynamicRecord(projected.draft) || !isDynamicRecord(source.draft)) return projected;
    return {
      ...projected,
      draft: { ...projected.draft, ...present(source.draft, ["people", "talk", "agentsAnswer"]) },
    };
  }
  if (projected.type !== "send") return projected;
  const extra: Json = {};
  if (source.mentionMemberIds !== undefined) extra.mentionMemberIds = mentions(source.mentionMemberIds);
  if (source.askAgents !== undefined) extra.askAgents = boolean(source.askAgents);
  return { ...projected, ...extra };
}

export function withChannelGroupChat(path: string, projected: TeamProtocolV2Json, source: unknown): TeamProtocolV2Json {
  const route = pathname(path);
  if (route === CHANNEL_ROUTES.command) return withChannel(projected, source);
  if (route === CHANNEL_ROUTES.read) {
    if (!isDynamicRecord(projected) || !isDynamicRecord(source)) return projected;
    return {
      ...projected,
      channel: withChannel(projected.channel ?? null, source.channel),
      ...(source.agentStates === undefined ? {} : { agentStates: agentStates(source.agentStates) }),
    };
  }
  if (route !== CHANNEL_ROUTES.list || !Array.isArray(projected) || !Array.isArray(source)) return projected;
  return projected.map((summary, index) => withChannel(summary, source[index]));
}

export type GroupChatEvent =
  | { type: "channel-typing"; channelId: string; memberId: string; typing: boolean }
  | { type: "channel-people-changed"; channelId: string };

export function groupChatEvent(value: unknown): GroupChatEvent | null {
  if (!isDynamicRecord(value) || !isString(value.type)) return null;
  if (value.type === "channel-people-changed") {
    if (!isId(value.channelId)) throw new Error("Invalid group chat event.");
    return { type: value.type, channelId: value.channelId };
  }
  if (value.type !== "channel-typing") return null;
  if (!isId(value.channelId) || !isId(value.memberId) || typeof value.typing !== "boolean")
    throw new Error("Invalid group chat event.");
  return { type: value.type, channelId: value.channelId, memberId: value.memberId, typing: value.typing };
}

function isId(value: unknown): value is string {
  return isString(value) && value.length > 0 && value.length <= 128;
}
