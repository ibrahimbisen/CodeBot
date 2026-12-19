/** No row means off: a new account waits for the owner. */
export async function readAllowNew(database: D1Database): Promise<boolean> {
  const row = await database
    .prepare("SELECT allow_new FROM account_directory_settings WHERE id = 1")
    .first<{ allow_new: number }>();
  return row?.allow_new === 1;
}

/** Only accounts made after this change follow it. Accounts that exist keep their state. */
export async function setAllowNew(database: D1Database, allowNew: boolean, now: number): Promise<void> {
  await database
    .prepare(
      `INSERT INTO account_directory_settings(id, allow_new, changed_at) VALUES (1, ?, ?)
       ON CONFLICT(id) DO UPDATE SET allow_new = excluded.allow_new, changed_at = excluded.changed_at`,
    )
    .bind(allowNew ? 1 : 0, now)
    .run();
}

/** Goes in the batch that makes the account. It does nothing while the switch of the owner is off. */
export function allowNewAccount(database: D1Database, userId: string, now: number): D1PreparedStatement {
  return database
    .prepare(
      `INSERT INTO account_access(user_id, state, decided_at)
       SELECT id, 'allowed', ? FROM users
        WHERE id = ? AND EXISTS(SELECT 1 FROM account_directory_settings WHERE allow_new = 1)
       ON CONFLICT DO NOTHING`,
    )
    .bind(now, userId);
}
