CREATE TABLE chat_invitations (
  invite_id TEXT PRIMARY KEY,
  host_id TEXT NOT NULL,
  chat_key TEXT NOT NULL,
  chat_name TEXT NOT NULL,
  from_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  to_user_id TEXT REFERENCES users(id) ON DELETE CASCADE,
  to_email TEXT NOT NULL,
  by_email INTEGER NOT NULL CHECK (by_email IN (0, 1)),
  email_sent_at INTEGER,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  delivered_at INTEGER,
  seen_at INTEGER,
  claimed_at INTEGER,
  joined_at INTEGER,
  declined_at INTEGER,
  cancelled_at INTEGER
);

CREATE INDEX chat_invitations_to ON chat_invitations(to_user_id, expires_at);
CREATE INDEX chat_invitations_from ON chat_invitations(from_user_id, chat_key, created_at);
CREATE INDEX chat_invitations_host ON chat_invitations(host_id, chat_key);

CREATE TABLE chat_invite_blocks (
  user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  blocked_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, blocked_user_id)
);

CREATE TABLE account_push_devices (
  session_id TEXT PRIMARY KEY REFERENCES auth_sessions(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  token TEXT NOT NULL,
  environment TEXT NOT NULL CHECK (environment IN ('production', 'development')),
  updated_at INTEGER NOT NULL
);

CREATE TABLE account_confirmed_emails (
  user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  email TEXT NOT NULL,
  confirmed_at INTEGER NOT NULL
);
