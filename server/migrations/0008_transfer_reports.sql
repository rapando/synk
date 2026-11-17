-- Transfer reports (PROTOCOL §8.2 "Transfer reports"): what an app tells the server
-- about a finished transfer, for the administrator's dashboard. File name, type, size,
-- route, timing and outcome only; never contents. A report exists only if the device
-- sent it. Deleted with its reporter; the peer link is cleared when the peer's account
-- is deleted. Old rows are deleted by the maintenance job (SYNK_TRANSFER_REPORT_RETENTION_DAYS).
CREATE TABLE transfer_reports (
    id                 BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Client-chosen, per file; both sides of a transfer may report it.
    transfer_id        BYTEA    NOT NULL CHECK (octet_length(transfer_id) = 16),
    reporter_device    BIGINT   NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    peer_device        BIGINT   REFERENCES devices (id) ON DELETE SET NULL,
    direction          TEXT     NOT NULL CHECK (direction IN ('sent', 'received')),
    file_name          TEXT     NOT NULL CHECK (char_length(file_name) BETWEEN 1 AND 255),
    -- Lowercase extension without the dot ('' when none).
    file_ext           TEXT     NOT NULL CHECK (char_length(file_ext) <= 16),
    size_bytes         BIGINT   NOT NULL CHECK (size_bytes >= 0),
    route              TEXT     NOT NULL CHECK (route IN ('direct', 'relayed', 'held')),
    started_at         BIGINT   NOT NULL,
    finished_at        BIGINT   NOT NULL,
    duration_ms        BIGINT   NOT NULL CHECK (duration_ms >= 0),
    avg_bytes_per_sec  BIGINT   NOT NULL CHECK (avg_bytes_per_sec >= 0),
    outcome            TEXT     NOT NULL
        CHECK (outcome IN ('delivered', 'saved', 'failed', 'cancelled', 'expired')),
    reported_at        BIGINT   NOT NULL,
    UNIQUE (transfer_id, reporter_device)
);
CREATE INDEX transfer_reports_reported_at ON transfer_reports (reported_at DESC, id DESC);
CREATE INDEX transfer_reports_reporter ON transfer_reports (reporter_device, reported_at DESC);
CREATE INDEX transfer_reports_peer ON transfer_reports (peer_device) WHERE peer_device IS NOT NULL;
