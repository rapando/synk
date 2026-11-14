-- Security review M1: the receiver's signed delivery receipt (PROTOCOL.md §7.3
-- "Delivered"). Forward-only.
--
-- `POST /v1/holds/{id}/delivered` carries a CBOR `HoldReceipt` signed by the receiver's
-- transport key over the hold id, transfer id, file index, and root hash (the last three
-- are inside the sealed header). The server cannot read or check it; it stores it on the
-- tombstone and returns it in `GET /v1/holds/{id}`, the sender's list, and
-- `HoldDelivered`, so the sender marks the file delivered only on the receiver's word.
-- Rows delivered before this migration have no receipt (no released clients exist).

ALTER TABLE held_files
    ADD COLUMN receipt BYTEA NULL CHECK (octet_length(receipt) BETWEEN 1 AND 4096);
