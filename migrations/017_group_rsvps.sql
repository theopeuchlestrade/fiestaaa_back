-- Separate capabilities and rows: neither table is an event membership source.
CREATE TABLE event_group_links (
    event_id BIGINT PRIMARY KEY REFERENCES events(event_id) ON DELETE CASCADE,
    token_hash TEXT UNIQUE,
    label_ciphertext BYTEA NOT NULL,
    approved_date DATE NOT NULL,
    capacity INTEGER NOT NULL CHECK (capacity BETWEEN 1 AND 500),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE event_group_responses (
    response_id UUID PRIMARY KEY,
    event_id BIGINT NOT NULL REFERENCES event_group_links(event_id) ON DELETE CASCADE,
    link_hash TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    correction_hash TEXT NOT NULL,
    name_ciphertext BYTEA NOT NULL,
    attending BOOLEAN NOT NULL,
    corrected BOOLEAN NOT NULL DEFAULT FALSE,
    decision TEXT NOT NULL DEFAULT 'pending' CHECK (decision IN ('pending','confirmed','dismissed')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(event_id,link_hash,request_hash)
);

-- Restoring an event or changing its date back must not restore a published URL.
CREATE FUNCTION fiestaaa_revoke_group_link() RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.owner_user_id IS DISTINCT FROM OLD.owner_user_id THEN
        DELETE FROM event_group_links WHERE event_id=NEW.event_id;
    ELSIF NEW.deleted_at IS NOT NULL OR NEW.date_event IS DISTINCT FROM OLD.date_event THEN
        UPDATE event_group_links SET token_hash=NULL WHERE event_id=NEW.event_id;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER events_revoke_group_link
AFTER UPDATE OF deleted_at,date_event,owner_user_id ON events
FOR EACH ROW EXECUTE FUNCTION fiestaaa_revoke_group_link();

-- Calendar dates follow the event's zone. Never reopen a link after its original expiry.
CREATE VIEW group_rsvp_events AS
SELECT e.event_id, e.date_event, e.owner_user_id,
       LEAST(e.starts_at, ((e.invitation_deadline+1)::timestamp AT TIME ZONE e.timezone)) AS cutoff
FROM events e JOIN users u ON e.owner_user_id=u.id
WHERE e.deleted_at IS NULL AND NOT u.suspended;

CREATE VIEW active_group_links AS
SELECT l.event_id,l.token_hash,l.label_ciphertext,l.approved_date,l.capacity
FROM event_group_links l JOIN group_rsvp_events e USING(event_id)
WHERE l.token_hash IS NOT NULL AND e.date_event=l.approved_date
  AND clock_timestamp() < LEAST(l.expires_at,e.cutoff);
