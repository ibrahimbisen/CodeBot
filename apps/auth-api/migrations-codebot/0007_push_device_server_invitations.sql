ALTER TABLE account_push_devices ADD COLUMN server_invitations INTEGER NOT NULL DEFAULT 0 CHECK (server_invitations IN (0, 1));
