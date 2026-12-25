import { CHANNEL_PEOPLE_LIMIT } from "../ipc-chat-channels";
import { VISITING_AGENT_STATES, VISITING_AGENTS_LIMIT } from "../visiting-agents";
import {
  adminRoute,
  boolean,
  count,
  fields,
  identifier,
  list,
  nullable,
  type OptionalRouteCodec,
  oneOf,
  string,
} from "./admin-wire";

export const VISITING_AGENTS_CAPABILITY = "visiting-agents-v1";

export const VISITING_AGENTS_ROUTES = {
  channel: "/v1/channels/visiting",
} as const;

const LOOK = {
  avatarSeed: string(128),
  avatarHue: nullable(count),
  avatarColor: string(7),
};

const SHOWN_LOOK = { ...LOOK, avatarUrl: string(2_048) };
/** The base64 of the largest agent picture (512 KB). */
const PICTURE = fields({ version: identifier, mimeType: string(40), data: string(699_052) });

export const VISITING_AGENTS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    VISITING_AGENTS_ROUTES.channel,
    adminRoute(
      fields(
        {
          channelId: identifier,
          action: oneOf("list", "trust", "add", "remove", "work", "answer"),
        },
        {
          memberId: identifier,
          mayBring: boolean,
          name: string(200),
          agentId: identifier,
          status: oneOf("ready", "limit", "paused"),
          askId: identifier,
          text: string(8_000),
          ...LOOK,
          picture: nullable(PICTURE),
        },
      ),
      fields(
        {
          mayBring: boolean,
          canTrust: boolean,
          trusted: list(identifier, CHANNEL_PEOPLE_LIMIT),
          agents: list(
            fields(
              {
                agentId: identifier,
                name: string(120),
                ownerMemberId: identifier,
                ownerName: string(120),
                state: oneOf(...VISITING_AGENT_STATES),
                waiting: count,
              },
              SHOWN_LOOK,
            ),
            VISITING_AGENTS_LIMIT,
          ),
        },
        {
          former: list(fields({ agentId: identifier }, LOOK), 32),
          agentId: identifier,
          pictures: boolean,
          ask: fields({
            askId: identifier,
            question: string(8_000),
            askedBy: string(200),
            chatName: string(200),
            messages: list(fields({ author: string(200), kind: oneOf("person", "agent"), text: string(4_000) }), 30),
            others: list(string(120), VISITING_AGENTS_LIMIT),
          }),
        },
      ),
    ),
  ],
]);
