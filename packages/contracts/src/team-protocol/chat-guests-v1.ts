import { CHANNEL_INVITE_LIMIT, CHANNEL_PEOPLE_LIMIT } from "../ipc-chat-channels";
import {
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

export const CHAT_GUESTS_CAPABILITY = "chat-guests-v1";
export const CHAT_GUEST_VIEW_CAPABILITY = "chat-guest-view-v1";

export const CHAT_GUESTS_ROUTES = {
  channel: "/v1/channels/guests",
  server: "/v1/team/guests",
  view: "/v1/channels/guest-view",
} as const;

export const SERVER_GUEST_LIMIT = 1_000;

export const CHAT_GUESTS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    CHAT_GUESTS_ROUTES.channel,
    adminRoute(
      fields(
        {
          channelId: identifier,
          action: oneOf("list", "invite", "cancel", "set-agents", "remove", "make-member"),
        },
        {
          email: string(254),
          showEarlier: boolean,
          inviteId: identifier,
          mayAskAgents: boolean,
          memberId: identifier,
        },
      ),
      fields(
        {
          invites: list(
            fields(
              {
                inviteId: identifier,
                email: string(254),
                expiresAt: string(64),
                expired: boolean,
                showEarlier: boolean,
              },
              { inviteUrl: string(4096) },
            ),
            CHANNEL_INVITE_LIMIT,
          ),
          guests: list(
            fields(
              { memberId: identifier, name: string(120) },
              { avatarUrl: nullable(string(2048)), email: string(254) },
            ),
            CHANNEL_PEOPLE_LIMIT,
          ),
          mayAskAgents: boolean,
          canManage: boolean,
          canSetAgents: boolean,
        },
        { addedMemberId: identifier, memberInviteUrl: string(4096) },
      ),
    ),
  ],
  [
    CHAT_GUESTS_ROUTES.server,
    adminRoute(
      empty,
      fields({
        guests: list(
          fields(
            {
              memberId: identifier,
              name: string(120),
              email: string(254),
              channelId: identifier,
              chatName: nullable(string(200)),
              memberInvited: boolean,
            },
            { avatarUrl: nullable(string(2048)) },
          ),
          SERVER_GUEST_LIMIT,
        ),
      }),
    ),
  ],
  [
    CHAT_GUESTS_ROUTES.view,
    adminRoute(
      empty,
      fields(
        {
          channelId: identifier,
          memberId: identifier,
          chatName: string(200),
          hostName: string(120),
          mayAskAgents: boolean,
          agents: list(fields({ id: identifier, name: string(200) }), 100),
        },
        {
          looks: list(
            fields(
              { id: identifier, avatarSeed: string(128), avatarHue: nullable(count) },
              { avatarColor: string(7), avatarUrl: string(2048) },
            ),
            100,
          ),
        },
      ),
    ),
  ],
]);
