import {
  type DirectoryPerson,
  PEOPLE_DIRECTORY_LIMIT,
  type PeopleAccess,
  type PeopleDirectory,
  type PersonAccess,
} from "@codebot/contracts/chat-invitations";
import { OWN_ACCOUNT_ISSUER } from "../login/identity-store";
import { readAllowNew } from "./allow-new";

export const CAN_SIGN_IN_SQL = `EXISTS(
  SELECT 1 FROM account_identities
   WHERE account_identities.user_id = users.id AND account_identities.status = 'active'
     AND (account_identities.issuer <> '${OWN_ACCOUNT_ISSUER}'
       OR EXISTS(SELECT 1 FROM account_passwords WHERE account_passwords.user_id = users.id))
)`;

export const CONFIRMED_SQL = `EXISTS(
  SELECT 1 FROM account_confirmed_emails
   WHERE account_confirmed_emails.user_id = users.id AND account_confirmed_emails.email = users.email
)`;

interface PersonRow {
  id: string;
  email: string;
  name: string | null;
  avatar_url: string | null;
  known: number;
  confirmed: number;
  access: PersonAccess;
}

export interface DirectoryReader {
  userId: string;
  directoryOwnerId: string | null;
}

/**
 * What a reader may see. "owner" is the account `ACCOUNT_DIRECTORY_OWNER_ID`.
 * "allowed" has a row `allowed` in `account_access`. "waiting" has no row, or a row `refused`.
 * "legacy" is a service without an owner: nobody decides, so people who share a computer see each other.
 * Allowed people get only the list. The other rights of the owner stay with `seesAllAccounts`.
 */
export type ReaderLevel = "owner" | "allowed" | "waiting" | "legacy";

export function seesAllAccounts(reader: DirectoryReader): boolean {
  return reader.directoryOwnerId !== null && reader.userId === reader.directoryOwnerId;
}

const READER_LEVEL_SQL = `CASE
  WHEN ?1 IS NULL THEN 'legacy'
  WHEN ?2 = ?1 THEN 'owner'
  WHEN EXISTS(SELECT 1 FROM account_access WHERE user_id = ?2 AND state = 'allowed') THEN 'allowed'
  ELSE 'waiting'
END`;

export async function readerLevel(database: D1Database, reader: DirectoryReader): Promise<ReaderLevel> {
  const row = await database
    .prepare(`SELECT ${READER_LEVEL_SQL} AS level`)
    .bind(reader.directoryOwnerId, reader.userId)
    .first<{ level: ReaderLevel }>();
  return row?.level ?? "waiting";
}

const ACCESS_SQL = `CASE
  WHEN users.id = ?1 THEN 'allowed'
  ELSE COALESCE((SELECT state FROM account_access WHERE user_id = users.id), 'waiting')
END`;

/**
 * The only place that decides who is in a list of people. `findVisiblePerson` uses it too,
 * so an account that is hidden in the list cannot be invited by its ID.
 */
function peopleStatement(database: D1Database, reader: DirectoryReader, only: string | null, limit: number) {
  return database
    .prepare(
      `SELECT id, email, name, avatar_url, known, confirmed, access FROM (
         SELECT users.id, users.email, users.name, users.avatar_url,
                EXISTS(
                  SELECT 1 FROM remote_memberships mine
                    JOIN remote_memberships theirs ON theirs.host_id = mine.host_id AND theirs.status = 'active'
                   WHERE mine.user_id = ?2 AND mine.status = 'active' AND theirs.user_id = users.id
                ) AS known,
                ${CONFIRMED_SQL} AS confirmed,
                ${ACCESS_SQL} AS access,
                ${READER_LEVEL_SQL} AS level
           FROM users
          WHERE users.id <> ?2 AND (?3 IS NULL OR users.id = ?3) AND ${CAN_SIGN_IN_SQL}
       ) WHERE (level = 'owner' AND access IN ('allowed', 'waiting'))
            OR (level = 'allowed' AND access = 'allowed')
            OR (level = 'legacy' AND known = 1)
       ORDER BY name IS NULL, name COLLATE NOCASE, email LIMIT ?4`,
    )
    .bind(reader.directoryOwnerId, reader.userId, only, limit);
}

export async function readPeople(database: D1Database, reader: DirectoryReader): Promise<PeopleDirectory> {
  const level = await readerLevel(database, reader);
  const { results } = await peopleStatement(database, reader, null, PEOPLE_DIRECTORY_LIMIT + 1).all<PersonRow>();
  const people = results.slice(0, PEOPLE_DIRECTORY_LIMIT).map(
    (row): DirectoryPerson => ({
      userId: row.id,
      email: row.email,
      name: row.name,
      avatarUrl: row.avatar_url,
      known: row.known === 1,
      unconfirmed: row.confirmed !== 1,
      ...(level === "owner" && row.access !== "allowed" ? { access: row.access } : {}),
    }),
  );
  return {
    scope: level === "legacy" ? "known" : level === "waiting" ? "none" : "all",
    truncated: results.length > PEOPLE_DIRECTORY_LIMIT,
    people,
    ...(level === "owner" ? { manage: true as const } : {}),
  };
}

export async function findVisiblePerson(
  database: D1Database,
  reader: DirectoryReader,
  userId: string,
): Promise<{ userId: string; email: string } | null> {
  const row = await peopleStatement(database, reader, userId, 1).first<PersonRow>();
  return row ? { userId: row.id, email: row.email } : null;
}

interface AccessRow {
  id: string;
  email: string;
  name: string | null;
  avatar_url: string | null;
  confirmed: number;
  access: PersonAccess;
  created_at: number;
}

/** The list of the owner, with every account that can sign in. The caller checks that the reader is the owner. */
export async function readPeopleAccess(database: D1Database, ownerId: string): Promise<PeopleAccess> {
  const { results } = await database
    .prepare(
      `SELECT users.id, users.email, users.name, users.avatar_url, users.created_at,
              ${CONFIRMED_SQL} AS confirmed, ${ACCESS_SQL} AS access
         FROM users
        WHERE users.id <> ?1 AND ${CAN_SIGN_IN_SQL}
        ORDER BY CASE ${ACCESS_SQL} WHEN 'waiting' THEN 0 WHEN 'allowed' THEN 1 ELSE 2 END,
                 users.created_at DESC, users.id LIMIT ?2`,
    )
    .bind(ownerId, PEOPLE_DIRECTORY_LIMIT + 1)
    .all<AccessRow>();
  return {
    supported: true,
    allowNew: await readAllowNew(database),
    truncated: results.length > PEOPLE_DIRECTORY_LIMIT,
    people: results.slice(0, PEOPLE_DIRECTORY_LIMIT).map((row) => ({
      userId: row.id,
      email: row.email,
      name: row.name,
      avatarUrl: row.avatar_url,
      access: row.access,
      unconfirmed: row.confirmed !== 1,
      createdAt: row.created_at,
    })),
  };
}

/** Sets the state of one account. Returns false when the account does not exist. */
export async function setPersonAccess(
  database: D1Database,
  userId: string,
  access: PersonAccess,
  now: number,
): Promise<boolean> {
  const found = await database.prepare("SELECT 1 AS found FROM users WHERE id = ?").bind(userId).first();
  if (!found) return false;
  if (access === "waiting") {
    await database.prepare("DELETE FROM account_access WHERE user_id = ?").bind(userId).run();
  } else {
    await database
      .prepare(
        `INSERT INTO account_access(user_id, state, decided_at) VALUES (?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET state = excluded.state, decided_at = excluded.decided_at`,
      )
      .bind(userId, access, now)
      .run();
  }
  return true;
}
