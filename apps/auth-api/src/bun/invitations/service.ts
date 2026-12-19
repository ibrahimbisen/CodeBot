import {
  CHAT_NAME_LIMIT,
  type ChatInvitationBlock,
  type IncomingChatInvitation,
  type PeopleAccess,
  type PeopleDirectory,
  type PersonAccess,
  type SentChatInvitation,
} from "@codebot/contracts/chat-invitations";
import { Effect, Schema } from "effect";
import { randomToken, sha256 } from "../../server/crypto";
import { RemoteControlPlaneError } from "../../server/remote-control-plane";
import type { AuthUser } from "../../server/types";
import { setAllowNew } from "../people/allow-new";
import { findVisiblePerson, readPeople, readPeopleAccess, seesAllAccounts, setPersonAccess } from "../people/directory";
import { ChatInvitationStore, type InvitationKind, type InvitationRole } from "./store";

export function serverChatKey(hostId: string): string {
  return `server:${hostId}`;
}

const DAY_MS = 24 * 60 * 60_000;
const INVITATION_LIFE_MS = 30 * DAY_MS;
const WAIT_AFTER_DECLINE_MS = DAY_MS;
const MAXIMUM_DECLINES = 3;

class ChatInvitationStoreError extends Schema.TaggedError<ChatInvitationStoreError>()("ChatInvitationStoreError", {}) {}

export type ChatInvitationFailure = RemoteControlPlaneError | ChatInvitationStoreError;

export type InvitedPerson = { userId: string } | { email: string };

export type ChatInvitationRequest = InvitedPerson & { hostId: string; chatKey: string; chatName: string };

/** The owner chooses the role. The invited person cannot change it. */
export type ServerInvitationRequest = InvitedPerson & { hostId: string; role: InvitationRole };

interface InvitationInput {
  kind: InvitationKind;
  role: InvitationRole;
  hostId: string;
  chatKey: string;
  chatName: string;
  person: InvitedPerson;
}

const SERVER_NAME_FALLBACK = "Server";

export interface CreatedChatInvitation {
  inviteId: string;
  token: string;
  email: string;
  expiresAt: number;
  invitation: SentChatInvitation;
}

interface Invitee {
  userId: string | null;
  email: string;
  byEmail: boolean;
}

function storeCall<A>(operation: () => Promise<A>): Effect.Effect<A, ChatInvitationStoreError> {
  return Effect.tryPromise({ try: operation, catch: () => new ChatInvitationStoreError({}) });
}

function refused(status: number, code: string, message: string): RemoteControlPlaneError {
  return new RemoteControlPlaneError(status, code, message);
}

const inviteInvalid = () => refused(404, "invite_invalid", "The invitation is invalid or expired.");
const personNotFound = () => refused(404, "person_not_found", "This person was not found.");
const permissionDenied = () =>
  refused(403, "remote_permission_denied", "The account cannot perform this remote operation.");

export class ChatInvitationService {
  readonly emailOn: boolean;
  readonly #database: D1Database;
  readonly #directoryOwnerId: string | null;
  readonly #store: ChatInvitationStore;
  readonly #flushAuthEvents: () => void;
  readonly #invited: (inviteId: string) => void;
  readonly #now: () => number;

  constructor(input: {
    database: D1Database;
    directoryOwnerId: string | null;
    emailOn: boolean;
    flushAuthEvents: () => void;
    invited: (inviteId: string) => void;
    now?: () => number;
  }) {
    this.emailOn = input.emailOn;
    this.#database = input.database;
    this.#directoryOwnerId = input.directoryOwnerId;
    this.#store = new ChatInvitationStore(input.database, input.directoryOwnerId);
    this.#flushAuthEvents = input.flushAuthEvents;
    this.#invited = input.invited;
    this.#now = input.now ?? Date.now;
  }

  people(userId: string): Effect.Effect<PeopleDirectory, ChatInvitationFailure> {
    return storeCall(() => readPeople(this.#database, { userId, directoryOwnerId: this.#directoryOwnerId }));
  }

  /** Only the owner may read the list of access and change it. This is the check; the window only hides the buttons. */
  readonly #requireOwner = (userId: string): Effect.Effect<string, ChatInvitationFailure> =>
    this.#directoryOwnerId !== null && userId === this.#directoryOwnerId
      ? Effect.succeed(this.#directoryOwnerId)
      : Effect.fail(permissionDenied());

  peopleAccess(userId: string): Effect.Effect<PeopleAccess, ChatInvitationFailure> {
    return this.#requireOwner(userId).pipe(
      Effect.flatMap((ownerId) => storeCall(() => readPeopleAccess(this.#database, ownerId))),
    );
  }

  setAllowNew(userId: string, allowNew: boolean): Effect.Effect<void, ChatInvitationFailure> {
    return this.#requireOwner(userId).pipe(
      Effect.flatMap(() => storeCall(() => setAllowNew(this.#database, allowNew, this.#now()))),
    );
  }

  readonly setPersonAccess = Effect.fn("ChatInvitationService.setPersonAccess")(function* (
    this: ChatInvitationService,
    userId: string,
    targetId: string,
    access: PersonAccess,
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    yield* this.#requireOwner(userId);
    if (targetId === userId) return yield* refused(400, "access_self", "The owner needs no permission.");
    const found = yield* storeCall(() => setPersonAccess(this.#database, targetId, access, this.#now()));
    if (!found) return yield* personNotFound();
  });

  create(user: AuthUser, request: ChatInvitationRequest): Effect.Effect<CreatedChatInvitation, ChatInvitationFailure> {
    const { hostId, chatKey, chatName, ...person } = request;
    return this.#make(user, { kind: "chat", role: "member", hostId, chatKey, chatName, person });
  }

  /** An invitation to the whole server. The name of the server is the one the service holds, not one from the caller. */
  readonly createServer = Effect.fn("ChatInvitationService.createServer")(function* (
    this: ChatInvitationService,
    user: AuthUser,
    request: ServerInvitationRequest,
  ): Effect.fn.Return<CreatedChatInvitation, ChatInvitationFailure> {
    const { hostId, role, ...person } = request;
    if (!(yield* storeCall(() => this.#store.mayInvite(hostId, user.id)))) return yield* permissionDenied();
    const name = yield* storeCall(() => this.#store.hostName(hostId));
    const chatName = (name ?? "").trim().slice(0, CHAT_NAME_LIMIT) || SERVER_NAME_FALLBACK;
    return yield* this.#make(user, { kind: "server", role, hostId, chatKey: serverChatKey(hostId), chatName, person });
  });

  readonly sentForServer = Effect.fn("ChatInvitationService.sentForServer")(function* (
    this: ChatInvitationService,
    userId: string,
    hostId: string,
  ): Effect.fn.Return<SentChatInvitation[], ChatInvitationFailure> {
    if (!(yield* storeCall(() => this.#store.mayInvite(hostId, userId)))) return yield* permissionDenied();
    return yield* storeCall(() => this.#store.sentForServer(hostId, userId, this.#now()));
  });

  readonly #make = Effect.fn("ChatInvitationService.make")(function* (
    this: ChatInvitationService,
    user: AuthUser,
    input: InvitationInput,
  ): Effect.fn.Return<CreatedChatInvitation, ChatInvitationFailure> {
    const { hostId, chatKey, chatName, kind, role } = input;
    if (!(yield* storeCall(() => this.#store.mayInvite(hostId, user.id)))) return yield* permissionDenied();
    const invitee = yield* this.#invitee(user, input.person);
    if (yield* storeCall(() => this.#store.inAddress(hostId, invitee.email))) {
      return yield* refused(409, "already_joined", "This person is already in this chat.");
    }
    const toUserId = yield* this.#reachableAccount(user, invitee, chatKey);
    const createdAt = this.#now();
    const expiresAt = createdAt + INVITATION_LIFE_MS;
    const inviteId = crypto.randomUUID();
    const token = randomToken();
    const tokenHash = yield* sha256(token).pipe(Effect.mapError(() => new ChatInvitationStoreError({})));
    const created = yield* storeCall(() =>
      this.#store.create({
        kind,
        role,
        inviteId,
        tokenHash,
        hostId,
        chatKey,
        chatName,
        fromUserId: user.id,
        toUserId,
        toEmail: invitee.email,
        byEmail: invitee.byEmail,
        createdAt,
        expiresAt,
      }),
    );
    if (!created) {
      if (!(yield* storeCall(() => this.#store.mayInvite(hostId, user.id)))) return yield* permissionDenied();
      return yield* refused(429, "invite_limit_reached", "Too many invitations. Try again tomorrow.");
    }
    const invitation = yield* storeCall(() => this.#store.sentOne(user.id, inviteId, createdAt));
    if (!invitation) return yield* new ChatInvitationStoreError({});
    this.#flushAuthEvents();
    // An iPhone app that is older than this feature shows no card for a server invitation, so it gets no push for one.
    if (toUserId && kind === "chat") this.#invited(inviteId);
    return { inviteId, token, email: invitee.email, expiresAt, invitation };
  });

  sent(userId: string, chatKey: string): Effect.Effect<SentChatInvitation[], ChatInvitationFailure> {
    return storeCall(() => this.#store.sent(userId, chatKey, this.#now()));
  }

  inbox(userId: string, servers = false): Effect.Effect<IncomingChatInvitation[], ChatInvitationFailure> {
    return storeCall(() => this.#store.inbox(userId, this.#now(), null, servers));
  }

  readonly seen = Effect.fn("ChatInvitationService.seen")(function* (
    this: ChatInvitationService,
    userId: string,
    inviteIds: readonly string[],
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    if (yield* storeCall(() => this.#store.seen(userId, inviteIds, this.#now()))) this.#flushAuthEvents();
  });

  readonly decline = Effect.fn("ChatInvitationService.decline")(function* (
    this: ChatInvitationService,
    userId: string,
    inviteId: string,
    block: boolean,
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    const outcome = yield* storeCall(() => this.#store.decline(userId, inviteId, block, this.#now()));
    if (outcome === "missing") return yield* inviteInvalid();
    this.#flushAuthEvents();
  });

  readonly claim = Effect.fn("ChatInvitationService.claim")(function* (
    this: ChatInvitationService,
    user: AuthUser,
    token: string,
  ): Effect.fn.Return<IncomingChatInvitation, ChatInvitationFailure> {
    const tokenHash = yield* sha256(token).pipe(Effect.mapError(() => new ChatInvitationStoreError({})));
    const now = this.#now();
    const found = yield* storeCall(() => this.#store.byToken(tokenHash));
    if (!found || found.expiresAt <= now) return yield* inviteInvalid();
    const forCaller = found.toUserId ? found.toUserId === user.id : found.toEmail === user.email.trim().toLowerCase();
    if (!forCaller) return yield* refused(403, "invite_email_mismatch", "The invitation is for another account.");
    if (yield* storeCall(() => this.#store.claim(user.id, found.inviteId, now))) this.#flushAuthEvents();
    const [invitation] = yield* storeCall(() => this.#store.inbox(user.id, now, found.inviteId));
    return invitation ?? (yield* inviteInvalid());
  });

  blocks(userId: string): Effect.Effect<ChatInvitationBlock[], ChatInvitationFailure> {
    return storeCall(() => this.#store.blocks(userId));
  }

  readonly block = Effect.fn("ChatInvitationService.block")(function* (
    this: ChatInvitationService,
    userId: string,
    blockedUserId: string,
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    if (!(yield* storeCall(() => this.#store.block(userId, blockedUserId, this.#now())))) {
      return yield* personNotFound();
    }
    this.#flushAuthEvents();
  });

  readonly unblock = Effect.fn("ChatInvitationService.unblock")(function* (
    this: ChatInvitationService,
    userId: string,
    blockedUserId: string,
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    yield* storeCall(() => this.#store.unblock(userId, blockedUserId, this.#now()));
    this.#flushAuthEvents();
  });

  readonly savePushDevice = Effect.fn("ChatInvitationService.savePushDevice")(function* (
    this: ChatInvitationService,
    sessionToken: string,
    device: { token: string; environment: "production" | "development" },
  ): Effect.fn.Return<boolean, ChatInvitationFailure> {
    const tokenHash = yield* sha256(sessionToken).pipe(Effect.mapError(() => new ChatInvitationStoreError({})));
    return yield* storeCall(() => this.#store.savePushDevice(tokenHash, device, this.#now()));
  });

  readonly removePushDevice = Effect.fn("ChatInvitationService.removePushDevice")(function* (
    this: ChatInvitationService,
    sessionToken: string,
  ): Effect.fn.Return<void, ChatInvitationFailure> {
    const tokenHash = yield* sha256(sessionToken).pipe(Effect.mapError(() => new ChatInvitationStoreError({})));
    yield* storeCall(() => this.#store.removePushDevice(tokenHash));
  });

  prune(): Effect.Effect<number, ChatInvitationFailure> {
    return storeCall(() => this.#store.prune(this.#now()));
  }

  readonly #invitee = Effect.fn("ChatInvitationService.invitee")(function* (
    this: ChatInvitationService,
    user: AuthUser,
    person: InvitedPerson,
  ): Effect.fn.Return<Invitee, ChatInvitationFailure> {
    const self = () => refused(400, "invite_self", "You cannot invite yourself.");
    if ("email" in person) {
      if (person.email === user.email.trim().toLowerCase()) return yield* self();
      const userId = yield* storeCall(() => this.#store.confirmedAccountByEmail(person.email));
      return { userId, email: person.email, byEmail: true };
    }
    if (person.userId === user.id) return yield* self();
    const reader = { userId: user.id, directoryOwnerId: this.#directoryOwnerId };
    const found = yield* storeCall(() => findVisiblePerson(this.#database, reader, person.userId));
    if (!found) return yield* personNotFound();
    return { userId: found.userId, email: found.email, byEmail: false };
  });

  readonly #reachableAccount = Effect.fn("ChatInvitationService.reachableAccount")(function* (
    this: ChatInvitationService,
    user: AuthUser,
    invitee: Invitee,
    chatKey: string,
  ): Effect.fn.Return<string | null, ChatInvitationFailure> {
    const { userId } = invitee;
    const declines = yield* storeCall(() => this.#store.declines(user.id, userId, chatKey));
    const mayAsk = declines.count < MAXIMUM_DECLINES && declines.last <= this.#now() - WAIT_AFTER_DECLINE_MS;
    if (!userId || mayAsk) return userId;
    const seesAll = seesAllAccounts({ userId: user.id, directoryOwnerId: this.#directoryOwnerId });
    if (invitee.byEmail && !seesAll) return null;
    return yield* refused(429, "invite_declined", "This person does not want this invitation.");
  });
}
