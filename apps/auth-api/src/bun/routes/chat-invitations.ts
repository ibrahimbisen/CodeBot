import {
  CHAT_INVITATION_SEEN_LIMIT,
  CHAT_INVITATIONS_CONFIG_VERSION,
  isChatKey,
  isChatName,
} from "@codebot/contracts/chat-invitations";
import { INPUT_LIMITS } from "@codebot/contracts/input-limits";
import { type DynamicRecord, isBoolean, isOneOf, isString } from "@codebot/contracts/runtime-values";
import { normalizeEmailAddress } from "@codebot/contracts/validation";
import { Effect } from "effect";
import { readJsonObject } from "../../server/json-body";
import { json } from "../http/responses";
import type { Router } from "../http/router";
import { type InvitedPerson, serverChatKey } from "../invitations/service";
import type { AccountServices } from "../services";
import { invalidRequest, noContent, signedIn } from "./signed-in";

const READS = { name: "chat-invitation-reads", calls: 600 };
const CREATES = { name: "chat-invitation-creates", calls: 120 };
const ANSWERS = { name: "chat-invitation-answers", calls: 300 };
const TOKEN_LIMIT = 512;
const SERVER_INVITATION_ROLES = ["member", "admin"] as const;
const FINGERPRINT_PATTERN = /^[A-Za-z0-9_-]{43,64}$/u;
const CONTROL_CHARACTER = /\p{Cc}/u;
const LINE_AND_DIRECTION_CHARACTERS = /[\u2028\u2029\u202A-\u202E\u2066-\u2069]/gu;

function isIdentifier(value: unknown): value is string {
  return isString(value) && value.length > 0 && value.length <= INPUT_LIMITS.identifier;
}

function readChatName(value: unknown): string | null {
  if (!isChatName(value) || CONTROL_CHARACTER.test(value)) return null;
  return value.replace(LINE_AND_DIRECTION_CHARACTERS, "").trim() || null;
}

function readPerson(body: DynamicRecord): InvitedPerson | null {
  if ((body.userId === undefined) === (body.email === undefined)) return null;
  if (body.userId !== undefined) return isIdentifier(body.userId) ? { userId: body.userId } : null;
  const email = isString(body.email) && normalizeEmailAddress(body.email);
  return email ? { email } : null;
}

function readFingerprint(value: unknown): boolean {
  return value === undefined || (isString(value) && FINGERPRINT_PATTERN.test(value));
}

export function registerChatInvitationRoutes(router: Router, services: AccountServices): void {
  const { invitations, remote } = services;

  router.get("/v2/chat-invitations/config", () =>
    json({ version: CHAT_INVITATIONS_CONFIG_VERSION, email: invitations.emailOn, serverInvitations: true }),
  );

  router.post(
    "/v2/remote/hosts/:hostId/chat-invitations",
    signedIn(services, CREATES, (user, { request, params }) =>
      Effect.gen(function* () {
        const body = yield* readJsonObject(request);
        const person = readPerson(body);
        const chatName = readChatName(body.chatName);
        const { chatKey } = body;
        const { hostId } = params;
        if (!person || !chatName || !hostId || !isChatKey(chatKey) || !readFingerprint(body.fingerprint)) {
          return invalidRequest();
        }
        return json(yield* invitations.create(user, { ...person, hostId, chatKey, chatName }), 201);
      }),
    ),
  );

  router.post(
    "/v2/remote/hosts/:hostId/server-invitations",
    signedIn(services, CREATES, (user, { request, params }) =>
      Effect.gen(function* () {
        const body = yield* readJsonObject(request);
        const person = readPerson(body);
        const { role } = body;
        const { hostId } = params;
        if (!person || !hostId || !isOneOf(SERVER_INVITATION_ROLES, role) || !isChatKey(serverChatKey(hostId))) {
          return invalidRequest();
        }
        return json(yield* invitations.createServer(user, { ...person, hostId, role }), 201);
      }),
    ),
  );

  router.get(
    "/v2/remote/hosts/:hostId/server-invitations",
    signedIn(services, READS, (user, { params }) =>
      Effect.gen(function* () {
        const { hostId } = params;
        if (!hostId || !isChatKey(serverChatKey(hostId))) return invalidRequest();
        return json({ invitations: yield* invitations.sentForServer(user.id, hostId) });
      }),
    ),
  );

  router.get(
    "/v2/chat-invitations/sent",
    signedIn(services, READS, (user, { url }) =>
      Effect.gen(function* () {
        const chatKey = url.searchParams.get("chatKey");
        if (!isChatKey(chatKey)) return invalidRequest();
        return json({ invitations: yield* invitations.sent(user.id, chatKey) });
      }),
    ),
  );

  router.get(
    "/v2/chat-invitations",
    signedIn(services, READS, (user, { url }) =>
      // Only an app that asks for `server` gets the invitations to a whole server. An older app sees chats only.
      invitations
        .inbox(user.id, (url.searchParams.get("kinds") ?? "").split(",").includes("server"))
        .pipe(Effect.map((list) => json({ invitations: list }))),
    ),
  );

  router.post(
    "/v2/chat-invitations/seen",
    signedIn(services, ANSWERS, (user, { request }) =>
      Effect.gen(function* () {
        const { inviteIds } = yield* readJsonObject(request);
        if (
          !Array.isArray(inviteIds) ||
          inviteIds.length < 1 ||
          inviteIds.length > CHAT_INVITATION_SEEN_LIMIT ||
          !inviteIds.every(isIdentifier)
        ) {
          return invalidRequest();
        }
        yield* invitations.seen(user.id, inviteIds);
        return noContent();
      }),
    ),
  );

  router.post(
    "/v2/chat-invitations/claim",
    signedIn(services, ANSWERS, (user, { request }) =>
      Effect.gen(function* () {
        const { token } = yield* readJsonObject(request);
        if (!isString(token) || !token || token.length > TOKEN_LIMIT) return invalidRequest();
        return json({ invitation: yield* invitations.claim(user, token) });
      }),
    ),
  );

  router.post(
    "/v2/chat-invitations/:inviteId/accept",
    signedIn(services, ANSWERS, (user, { params }) =>
      remote.acceptChatInvitation(user, params.inviteId ?? "").pipe(Effect.map((accepted) => json(accepted))),
    ),
  );

  router.post(
    "/v2/chat-invitations/:inviteId/decline",
    signedIn(services, ANSWERS, (user, { request, params }) =>
      Effect.gen(function* () {
        const hasBody = request.body !== null && request.headers.get("Content-Length") !== "0";
        const body: DynamicRecord = hasBody ? yield* readJsonObject(request) : {};
        const block = body.block ?? false;
        if (!isBoolean(block)) return invalidRequest();
        yield* invitations.decline(user.id, params.inviteId ?? "", block);
        return noContent();
      }),
    ),
  );

  router.get(
    "/v2/chat-invitations/blocks",
    signedIn(services, READS, (user) => invitations.blocks(user.id).pipe(Effect.map((people) => json({ people })))),
  );

  router.put(
    "/v2/chat-invitations/blocks/:userId",
    signedIn(services, ANSWERS, (user, { params }) =>
      invitations.block(user.id, params.userId ?? "").pipe(Effect.map(noContent)),
    ),
  );

  router.delete(
    "/v2/chat-invitations/blocks/:userId",
    signedIn(services, ANSWERS, (user, { params }) =>
      invitations.unblock(user.id, params.userId ?? "").pipe(Effect.map(noContent)),
    ),
  );
}
