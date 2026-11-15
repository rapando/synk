-- Account approval and the admin dashboard (PROTOCOL.md §8.2 "Account approval",
-- "Admin dashboard"). Forward-only.
--
-- `devices.status`: only an `approved` device may use the server beyond `GET /v1/me`,
-- login, certificate rotation, its event stream, and removing its push token. New
-- devices start `pending` when SYNK_REQUIRE_APPROVAL is on (the default), `approved`
-- otherwise. Every device registered before this migration is `approved`.
ALTER TABLE devices
    ADD COLUMN status TEXT NOT NULL DEFAULT 'approved'
        CHECK (status IN ('pending', 'approved', 'rejected', 'disabled')),
    -- Unix seconds of the last status change (NULL: never changed since registration
    -- or this migration).
    ADD COLUMN status_changed_at BIGINT,
    -- Who changed it: 'admin' (the dashboard) or 'auto' (approval not required).
    ADD COLUMN status_changed_by TEXT
        CHECK (status_changed_by IN ('admin', 'auto'));
-- Inserts name the status explicitly from now on.
ALTER TABLE devices ALTER COLUMN status DROP DEFAULT;

-- The dashboard lists active devices by status, oldest registration first.
CREATE INDEX devices_status_active ON devices (status, created_at) WHERE released_at IS NULL;

-- Admin dashboard sessions. Only SHA-256 of the cookie token is stored.
CREATE TABLE admin_sessions (
    token_hash  BYTEA  PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    created_at  BIGINT NOT NULL,
    expires_at  BIGINT NOT NULL
);
CREATE INDEX admin_sessions_expires_at ON admin_sessions (expires_at);
