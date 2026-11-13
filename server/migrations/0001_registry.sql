-- Task 6: username registry, login challenges, sessions (PROTOCOL.md §3.3, §8, §12 P3).
-- Forward-only. Times are Unix seconds (BIGINT), the unit of the API and of the
-- server's injectable clock.

-- One row per registered device. A released row (90 days without login) is kept but no
-- longer owns its username or keys: the unique indexes cover active rows only, so the
-- username can be registered again.
CREATE TABLE devices (
    id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Normalised by synk_proto::username (lowercase a-z 0-9 . _, 3-24 chars).
    username        TEXT   NOT NULL
        CHECK (username = lower(username) AND char_length(username) BETWEEN 3 AND 24),
    -- P-256, uncompressed SEC1.
    device_key      BYTEA  NOT NULL CHECK (octet_length(device_key) = 65),
    -- Ed25519; current certified key (iroh endpoint id, login key).
    transport_key   BYTEA  NOT NULL CHECK (octet_length(transport_key) = 32),
    -- X25519; current certified hold key.
    hold_key        BYTEA  NOT NULL CHECK (octet_length(hold_key) = 32),
    -- Current DeviceCert, CBOR (synk_proto encoding).
    cert            BYTEA  NOT NULL,
    cert_generation BIGINT NOT NULL CHECK (cert_generation >= 1),
    created_at      BIGINT NOT NULL,
    -- Registration counts as a login.
    last_login_at   BIGINT NOT NULL,
    released_at     BIGINT
);

-- Case-insensitive uniqueness (usernames are already lowercase; lower() keeps the rule
-- even if that ever changes).
CREATE UNIQUE INDEX devices_username_active
    ON devices (lower(username)) WHERE released_at IS NULL;
-- One username per device key.
CREATE UNIQUE INDEX devices_device_key_active
    ON devices (device_key) WHERE released_at IS NULL;
CREATE UNIQUE INDEX devices_transport_key_active
    ON devices (transport_key) WHERE released_at IS NULL;
-- The release job scans active devices by last login.
CREATE INDEX devices_last_login_active
    ON devices (last_login_at) WHERE released_at IS NULL;

-- Single-use challenges, bound to a purpose and a subject. `subject` is SHA-256 of the
-- purpose-specific subject (username + device key, transport key, or session).
CREATE TABLE challenges (
    id          BYTEA  PRIMARY KEY CHECK (octet_length(id) = 16),
    nonce       BYTEA  NOT NULL CHECK (octet_length(nonce) = 32),
    purpose     TEXT   NOT NULL CHECK (purpose IN ('register', 'login', 'rotate')),
    subject     BYTEA  NOT NULL CHECK (octet_length(subject) = 32),
    created_at  BIGINT NOT NULL,
    expires_at  BIGINT NOT NULL,
    used_at     BIGINT
);
CREATE INDEX challenges_expires_at ON challenges (expires_at);

-- Sessions. Only SHA-256 of the bearer token is stored.
CREATE TABLE sessions (
    token_hash  BYTEA  PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    device_id   BIGINT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    created_at  BIGINT NOT NULL,
    expires_at  BIGINT NOT NULL
);
CREATE INDEX sessions_device_id ON sessions (device_id);
CREATE INDEX sessions_expires_at ON sessions (expires_at);
