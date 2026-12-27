-- Firebase Installation ID (FID) direct-send: a device identifier is either a
-- classic FCM registration token ('token') or a Firebase Installation ID
-- ('fid'). The FCM v1 send API addresses them with the matching message field
-- (token vs fid). Existing rows keep the 'token' default.
ALTER TABLE user_devices
    ADD COLUMN token_kind TEXT NOT NULL DEFAULT 'token'
    CHECK (token_kind IN ('token', 'fid'));
