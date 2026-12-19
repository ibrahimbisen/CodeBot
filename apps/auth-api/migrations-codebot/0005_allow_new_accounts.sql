CREATE TABLE account_directory_settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  allow_new INTEGER NOT NULL CHECK (allow_new IN (0, 1)),
  changed_at INTEGER NOT NULL
);
