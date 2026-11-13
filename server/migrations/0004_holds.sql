-- Task 9: the hold store (PROTOCOL.md §7.3, §12 P3; synk-server skill "Hold store rules").
-- Forward-only. Times are Unix seconds (BIGINT).
--
-- One row per held file. The ciphertext lives in object storage (server/src/storage.rs)
-- under keys made of the hold id and the segment index only; this table keeps the
-- metadata the server may see (PROTOCOL §7.2): who sends to whom, sizes, timestamps.
--
-- Lifecycle (`state`): uploading -> ready -> delivered | expired, and uploading | ready
-- -> cancelled; an upload idle for 24 h also ends as expired (with completed_at NULL).
-- A terminal row is a tombstone: `ended_at` is when it ended, `objects_deleted_at` when
-- its objects were confirmed deleted (until then the sweeper keeps retrying). Tombstones
-- let the sender learn delivered/expired after being offline; they are deleted 7 days
-- after `ended_at` (SYNK_HOLD_TOMBSTONE_SECS), or as soon as their objects are gone when
-- either device was released. Expiry is also checked on every read, so a row still
-- marked 'ready' after `expires_at` is never served (the sweeper may be behind).

CREATE TABLE held_files (
    id                 BYTEA    PRIMARY KEY CHECK (octet_length(id) = 16),
    sender_device      BIGINT   NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    receiver_device    BIGINT   NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    -- Plaintext size; with leaf_log2 it fixes every segment's ciphertext length
    -- (synk_proto::chunking::LeafLayout::held_segment_len). Quotas count this.
    size               BIGINT   NOT NULL CHECK (size >= 0),
    leaf_log2          SMALLINT NOT NULL CHECK (leaf_log2 BETWEEN 10 AND 24),
    -- Number of segments ("chunks"), derived from size and leaf_log2 at create.
    chunk_count        BIGINT   NOT NULL CHECK (chunk_count >= 0),
    -- Exact length of the header envelope object.
    header_len         INTEGER  NOT NULL CHECK (header_len > 0),
    header_uploaded    BOOLEAN  NOT NULL DEFAULT FALSE,
    -- The set of stored segments: bit i (PostgreSQL get_bit/set_bit numbering, i.e.
    -- byte i / 8, bit i % 8 from the least significant) is set once segment i is stored.
    -- ceil(chunk_count / 8) bytes.
    uploaded_chunks    BYTEA    NOT NULL,
    state              TEXT     NOT NULL DEFAULT 'uploading'
        CHECK (state IN ('uploading', 'ready', 'delivered', 'expired', 'cancelled')),
    created_at         BIGINT   NOT NULL,
    -- Last create, header, or segment write; an upload idle for 24 h is dropped.
    last_activity_at   BIGINT   NOT NULL,
    completed_at       BIGINT,
    -- completed_at + 24 h.
    expires_at         BIGINT,
    delivered_at       BIGINT,
    cancelled_at       BIGINT,
    -- When the row became terminal (delivered, expired, cancelled).
    ended_at           BIGINT,
    -- When the sweeper or the handler confirmed every object of the hold deleted.
    objects_deleted_at BIGINT,
    CHECK (sender_device <> receiver_device),
    CHECK (octet_length(uploaded_chunks) = (chunk_count + 7) / 8),
    CHECK ((state IN ('uploading', 'ready')) = (ended_at IS NULL)),
    CHECK (state <> 'ready' OR (completed_at IS NOT NULL AND expires_at IS NOT NULL)),
    CHECK (state <> 'delivered' OR delivered_at IS NOT NULL),
    CHECK (state <> 'cancelled' OR cancelled_at IS NOT NULL),
    CHECK (objects_deleted_at IS NULL OR ended_at IS NOT NULL)
);

-- Quota: the sender's holds that still occupy storage.
CREATE INDEX held_files_sender_open ON held_files (sender_device)
    WHERE state IN ('uploading', 'ready');
-- `GET /v1/holds?role=sender` (tombstones included).
CREATE INDEX held_files_sender_created ON held_files (sender_device, created_at);
-- `GET /v1/holds?role=receiver`.
CREATE INDEX held_files_receiver_ready ON held_files (receiver_device)
    WHERE state = 'ready';
-- Sweeper: expiry of ready holds, idle uploads, object deletion, tombstone purge.
CREATE INDEX held_files_ready_expires ON held_files (expires_at) WHERE state = 'ready';
CREATE INDEX held_files_uploading_activity ON held_files (last_activity_at)
    WHERE state = 'uploading';
CREATE INDEX held_files_objects_pending ON held_files (ended_at)
    WHERE ended_at IS NOT NULL AND objects_deleted_at IS NULL;
CREATE INDEX held_files_ended ON held_files (ended_at) WHERE ended_at IS NOT NULL;
-- Release cleanup looks holds up by receiver too.
CREATE INDEX held_files_receiver ON held_files (receiver_device);
