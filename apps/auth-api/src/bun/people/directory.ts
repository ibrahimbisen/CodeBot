import {
  type DirectoryPerson,
  PEOPLE_DIRECTORY_LIMIT,
  type PeopleDirectory,
} from "@codebot/contracts/chat-invitations";
import { OWN_ACCOUNT_ISSUER } from "../login/identity-store";

export const NEW_ACCOUNT_MS = 7 * 24 * 60 * 60_000;

export const CAN_SIGN_IN_SQL = `EXISTS(
  SELECT 1 FROM account_identities
   WHERE account_identities.user_id = users.id AND account_identities.status = 'active'
     AND (account_identities.issuer <> '${OWN_ACCOUNT_ISSUER}'
       OR EXISTS(SELECT 1 FROM account_passwords WHERE account_passwords.user_id = users.id))
)`;

const SHARES_ADDRESS_SQL = `EXISTS(
  SELECT 1 FROM remote_memberships mine
    JOIN remote_memberships theirs ON theirs.host_id = mine.host_id AND theirs.status = 'active'
   WHERE mine.user_id = ? AND mine.status = 'active' AND theirs.user_id = users.id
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
  created_at: number;
  known: number;
  confirmed: number;
}

export interface DirectoryReader {
  userId: string;
  directoryOwnerId: string | null;
}

export function seesAllAccounts(reader: DirectoryReader): boolean {
  return reader.directoryOwnerId !== null && reader.userId === reader.directoryOwnerId;
}

function peopleStatement(database: D1Database, reader: DirectoryReader, only: string | null, limit: number) {
  return database
    .prepare(
      `SELECT id, email, name, avatar_url, created_at, known, confirmed FROM (
         SELECT users.id, users.email, users.name, users.avatar_url, users.created_at,
                ${SHARES_ADDRESS_SQL} AS known, ${CONFIRMED_SQL} AS confirmed
           FROM users
          WHERE users.id <> ? AND (? IS NULL OR users.id = ?) AND ${CAN_SIGN_IN_SQL}
       ) WHERE ? = 1 OR known = 1
       ORDER BY name IS NULL, name COLLATE NOCASE, email LIMIT ?`,
    )
    .bind(reader.userId, reader.userId, only, only, seesAllAccounts(reader) ? 1 : 0, limit);
}

export async function readPeople(database: D1Database, reader: DirectoryReader, now: number): Promise<PeopleDirectory> {
  const { results } = await peopleStatement(database, reader, null, PEOPLE_DIRECTORY_LIMIT + 1).all<PersonRow>();
  const people = results.slice(0, PEOPLE_DIRECTORY_LIMIT).map(
    (row): DirectoryPerson => ({
      userId: row.id,
      email: row.email,
      name: row.name,
      avatarUrl: row.avatar_url,
      known: row.known === 1,
      unconfirmed: row.confirmed !== 1 && row.created_at > now - NEW_ACCOUNT_MS,
    }),
  );
  return {
    scope: seesAllAccounts(reader) ? "all" : "known",
    truncated: results.length > PEOPLE_DIRECTORY_LIMIT,
    people,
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
