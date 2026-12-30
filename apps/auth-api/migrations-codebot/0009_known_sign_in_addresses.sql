CREATE TABLE account_known_addresses (
  user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  address_hash TEXT NOT NULL,
  used_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, address_hash)
);

CREATE INDEX account_known_addresses_used_at ON account_known_addresses(used_at);
