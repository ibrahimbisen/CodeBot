CREATE TABLE account_access (
  user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  state TEXT NOT NULL CHECK (state IN ('allowed', 'refused')),
  decided_at INTEGER NOT NULL
);
