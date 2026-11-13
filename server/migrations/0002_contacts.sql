-- Task 7: contact add-edges and invites (SPEC §5 "Contacts", PROTOCOL.md §8.2).
-- Forward-only. Times are Unix seconds (BIGINT).
--
-- Two devices are connected when an edge exists in each direction and both edges are
-- bound to the other device (`to_device`), and both devices are active. A one-sided
-- edge is the adder's "waiting" entry and is visible to the adder only.
--
-- Release (90 days without login, jobs.rs): in the same transaction that sets
-- `devices.released_at`, every edge from or to the released device is deleted and its
-- open invites are cancelled. Every query also requires both devices to be active, so
-- a released device's rows never grant access even if a step is skipped.

CREATE TABLE contact_edges (
    from_device BIGINT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    -- What the adder typed (normalised). Kept even when no active device had that
    -- username at add time, so a waiting entry looks the same either way.
    to_username TEXT   NOT NULL
        CHECK (to_username = lower(to_username) AND char_length(to_username) BETWEEN 3 AND 24),
    -- The active device that owned `to_username` when the edge was made or completed;
    -- NULL when none did. Bound later when that username's owner adds back or an invite
    -- between the two is accepted.
    to_device   BIGINT REFERENCES devices (id) ON DELETE CASCADE,
    created_at  BIGINT NOT NULL,
    PRIMARY KEY (from_device, to_username),
    CHECK (to_device IS NULL OR to_device <> from_device)
);
-- At most one edge per ordered device pair.
CREATE UNIQUE INDEX contact_edges_pair ON contact_edges (from_device, to_device)
    WHERE to_device IS NOT NULL;
-- Reverse lookups ("who added me") and the release cleanup.
CREATE INDEX contact_edges_to_device ON contact_edges (to_device)
    WHERE to_device IS NOT NULL;

-- Invites. Only SHA-256 of the 256-bit bearer token is stored.
CREATE TABLE invites (
    id           BYTEA  PRIMARY KEY CHECK (octet_length(id) = 16),
    token_hash   BYTEA  NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    owner_device BIGINT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    created_at   BIGINT NOT NULL,
    expires_at   BIGINT NOT NULL,
    used_by      BIGINT REFERENCES devices (id) ON DELETE SET NULL,
    used_at      BIGINT,
    cancelled_at BIGINT,
    CHECK (used_by IS NULL OR used_at IS NOT NULL),
    CHECK (used_at IS NULL OR cancelled_at IS NULL)
);
-- The owner's open invites (listing, cancel on release).
CREATE INDEX invites_owner_open ON invites (owner_device)
    WHERE used_at IS NULL AND cancelled_at IS NULL;
-- Cleanup of long-finished invites.
CREATE INDEX invites_expires_at ON invites (expires_at);
