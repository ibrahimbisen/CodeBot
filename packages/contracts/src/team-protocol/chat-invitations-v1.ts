import { CHAT_INVITATION_DELIVERIES, CHAT_INVITATION_STATES } from "../chat-invitations";
import { CHANNEL_INVITE_LIMIT, CHANNEL_PEOPLE_LIMIT } from "../ipc-chat-channels";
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

export const CHAT_INVITATIONS_CAPABILITY = "chat-invitations-v1";

export const CHAT_INVITATIONS_ROUTES = {
  channel: "/v1/channels/invitations",
} as const;

export const CHAT_INVITATIONS_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    CHAT_INVITATIONS_ROUTES.channel,
    adminRoute(
      fields(
        {
          channelId: identifier,
          action: oneOf("list", "invite", "cancel"),
        },
        {
          userId: identifier,
          email: string(254),
          showEarlier: boolean,
          inviteId: identifier,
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
                state: oneOf(...CHAT_INVITATION_STATES),
                stateAt: count,
                delivery: oneOf(...CHAT_INVITATION_DELIVERIES),
              },
              { userId: identifier, name: string(120), inviteUrl: string(4096) },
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
        { sentInviteId: identifier, addedMemberId: identifier, memberInviteUrl: string(4096) },
      ),
    ),
  ],
]);
