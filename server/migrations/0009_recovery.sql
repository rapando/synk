-- Username recovery (PROTOCOL.md §3.3 "Recover username", §8.2). Forward-only.
--
-- A device whose data was wiped has lost its hardware key and so cannot log in, but its
-- username is still taken. The device asks for recovery; the administrator compares the
-- old and the new device in the dashboard and approves or rejects. On approval the
-- username's `devices` row is kept and gets the new device's keys.

-- What the app told the server about the hardware at registration (or at recovery), so
-- the administrator can compare. All NULL for devices registered before this migration
-- and for older clients that send none. The fingerprint identifies hardware: it is
-- shown to the administrator only as a short prefix and never logged above debug.
ALTER TABLE devices
    ADD COLUMN fingerprint  BYTEA CHECK (fingerprint IS NULL OR octet_length(fingerprint) = 32),
    ADD COLUMN platform     TEXT,
    ADD COLUMN model        TEXT,
    ADD COLUMN os           TEXT,
    ADD COLUMN device_name  TEXT;

-- Challenges for `POST /v1/recover`.
ALTER TABLE challenges DROP CONSTRAINT challenges_purpose_check;
ALTER TABLE challenges
    ADD CONSTRAINT challenges_purpose_check
        CHECK (purpose IN ('register', 'login', 'rotate', 'recover'));

-- Recovery requests. `token_hash` is SHA-256 of the claim token (never the token). The
-- new keys wait here until the administrator approves; the `devices` row is untouched
-- until then.
CREATE TABLE recovery_requests (
    id               BYTEA  PRIMARY KEY CHECK (octet_length(id) = 16),
    token_hash       BYTEA  NOT NULL CHECK (octet_length(token_hash) = 32),
    username         TEXT   NOT NULL
        CHECK (username = lower(username) AND char_length(username) BETWEEN 3 AND 24),
    -- The requesting device: same shapes as `devices`.
    device_key       BYTEA  NOT NULL CHECK (octet_length(device_key) = 65),
    transport_key    BYTEA  NOT NULL CHECK (octet_length(transport_key) = 32),
    hold_key         BYTEA  NOT NULL CHECK (octet_length(hold_key) = 32),
    cert             BYTEA  NOT NULL,
    cert_generation  BIGINT NOT NULL CHECK (cert_generation >= 1),
    fingerprint      BYTEA  CHECK (fingerprint IS NULL OR octet_length(fingerprint) = 32),
    platform         TEXT,
    model            TEXT,
    os               TEXT,
    device_name      TEXT,
    status           TEXT   NOT NULL
        CHECK (status IN ('pending', 'approved', 'rejected', 'closed')),
    created_at       BIGINT NOT NULL,
    -- Unix seconds after which an unanswered pending request reads as closed.
    expires_at       BIGINT NOT NULL,
    -- When the status left `pending`.
    decided_at       BIGINT,
    CHECK ((status = 'pending') = (decided_at IS NULL))
);

-- At most one open request per requesting device key: a repeat replaces the old one.
CREATE UNIQUE INDEX recovery_requests_pending_key
    ON recovery_requests (device_key) WHERE status = 'pending';
-- Cap per username; the dashboard's open list.
CREATE INDEX recovery_requests_pending_username
    ON recovery_requests (username, created_at) WHERE status = 'pending';
-- The dashboard's history.
CREATE INDEX recovery_requests_decided
    ON recovery_requests (decided_at) WHERE status IN ('approved', 'rejected');
