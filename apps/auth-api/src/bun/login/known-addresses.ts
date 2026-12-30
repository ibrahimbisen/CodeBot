import { Effect, Schema } from "effect";
import { deriveSecret, hmacSha256 } from "../../server/crypto";
import { UNKNOWN_SOURCE_IP } from "../http/source-ip";

const LABEL = "codebot/account-service/known-address/v1";
const KEEP_MS = 90 * 24 * 60 * 60_000;

class KnownAddressError extends Schema.TaggedError<KnownAddressError>()("KnownAddressError", {}) {}

/**
 * The network addresses from which an account signed in. The limit for all addresses together does not apply to them,
 * so that wrong passwords from other places do not keep the person out. The table holds a keyed hash, never an address.
 */
export class KnownAddresses {
  readonly #database: D1Database;
  readonly #secret: string;

  constructor(database: D1Database, secret: string) {
    this.#database = database;
    this.#secret = secret;
  }

  readonly has = Effect.fn("KnownAddresses.has")(function* (
    this: KnownAddresses,
    userId: string,
    sourceIp: string,
    now: number,
  ) {
    if (sourceIp === UNKNOWN_SOURCE_IP) return false;
    const addressHash = yield* this.#hash(userId, sourceIp);
    const row = yield* Effect.tryPromise({
      try: () =>
        this.#database
          .prepare(
            "SELECT 1 AS known FROM account_known_addresses WHERE user_id = ? AND address_hash = ? AND used_at > ?",
          )
          .bind(userId, addressHash, now - KEEP_MS)
          .first<{ known: number }>(),
      catch: () => new KnownAddressError({}),
    });
    return row !== null;
  });

  readonly add = Effect.fn("KnownAddresses.add")(function* (
    this: KnownAddresses,
    userId: string,
    sourceIp: string,
    now: number,
  ) {
    if (sourceIp === UNKNOWN_SOURCE_IP) return;
    const addressHash = yield* this.#hash(userId, sourceIp);
    yield* Effect.tryPromise({
      try: () =>
        this.#database
          .prepare(
            `INSERT INTO account_known_addresses(user_id, address_hash, used_at) VALUES (?, ?, ?)
             ON CONFLICT(user_id, address_hash) DO UPDATE SET used_at = excluded.used_at`,
          )
          .bind(userId, addressHash, now)
          .run(),
      catch: () => new KnownAddressError({}),
    });
  });

  pruneStatement(now: number): D1PreparedStatement {
    return this.#database.prepare("DELETE FROM account_known_addresses WHERE used_at <= ?").bind(now - KEEP_MS);
  }

  readonly #hash = Effect.fn("KnownAddresses.hash")(function* (this: KnownAddresses, userId: string, sourceIp: string) {
    return yield* deriveSecret(this.#secret, LABEL).pipe(
      Effect.flatMap((key) => hmacSha256(key, `${userId}\n${sourceIp}`)),
      Effect.mapError(() => new KnownAddressError({})),
    );
  });
}
