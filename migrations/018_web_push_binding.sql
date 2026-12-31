-- Only explicitly opted-in web devices carry a session binding.
ALTER TABLE user_devices
    ADD COLUMN web_binding UUID,
    ADD COLUMN web_session_hash TEXT,
    ADD COLUMN web_session_version BIGINT,
    ADD COLUMN web_session_expires_at TIMESTAMPTZ,
    ADD CONSTRAINT web_binding_complete CHECK (
        (web_binding IS NULL AND web_session_hash IS NULL AND web_session_version IS NULL AND web_session_expires_at IS NULL)
        OR (platform='web' AND web_binding IS NOT NULL AND web_session_hash IS NOT NULL
            AND web_session_version IS NOT NULL AND web_session_expires_at IS NOT NULL)
    );

-- Retries retain their logical message ID, even across worker restarts.
ALTER TABLE notification_outbox
    ADD COLUMN notification_id UUID NOT NULL DEFAULT gen_random_uuid();
