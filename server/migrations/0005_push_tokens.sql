-- Task 18: push tokens for held-file wake-up (PROTOCOL.md §8.2 "Push").
-- Forward-only. Times are Unix seconds (BIGINT).
--
-- One token per device: `PUT /v1/push-token` replaces it, `DELETE /v1/push-token`
-- removes it, the release job removes it with the device's sessions, and an FCM
-- `UNREGISTERED` answer removes it. The token itself is needed to send, so it is
-- stored; it is a secret and never logged. `token_hash` (SHA-256 of the token) is
-- unique: a token registered by a new device (the app was reset on the same phone)
-- moves to that device instead of waking both.

CREATE TABLE push_tokens (
    device_id   BIGINT   PRIMARY KEY REFERENCES devices (id) ON DELETE CASCADE,
    -- synk_proto::api::PushPlatform in its JSON form ('android_fcm').
    platform    TEXT     NOT NULL,
    token_hash  BYTEA    NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    token       TEXT     NOT NULL CHECK (length(token) BETWEEN 1 AND 4096),
    updated_at  BIGINT   NOT NULL
);
