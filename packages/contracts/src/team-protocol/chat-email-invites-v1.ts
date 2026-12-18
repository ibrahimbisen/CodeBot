import { CHANNEL_INVITE_LIMIT } from "../ipc-chat-channels";
import { adminRoute, boolean, fields, identifier, list, type OptionalRouteCodec, oneOf, string } from "./admin-wire";

export const CHAT_EMAIL_INVITES_CAPABILITY = "chat-email-invites-v1";

export const CHAT_EMAIL_INVITES_ROUTE = "/v1/channels/people/invites";

export const CHAT_EMAIL_INVITES_CODECS: ReadonlyMap<string, OptionalRouteCodec> = new Map([
  [
    CHAT_EMAIL_INVITES_ROUTE,
    adminRoute(
      fields(
        { channelId: identifier, action: oneOf("list", "invite", "cancel") },
        { email: string(254), showEarlier: boolean, inviteId: identifier },
      ),
      fields({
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
      }),
    ),
  ],
]);
