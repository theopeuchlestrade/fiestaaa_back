-- Fix: the guard trigger skipped its block check for invitation writes whose
-- new status was not 'Waiting'. A blocked user could flip a surviving
-- 'Declined' invitation to 'Accepted' via the respond endpoint and regain
-- access to the blocker's event. The block check now applies to every
-- invitation INSERT or UPDATE, regardless of the new status.
CREATE OR REPLACE FUNCTION fiestaaa_guard_contact() RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE a BIGINT; b BIGINT;
BEGIN
 IF TG_TABLE_NAME='friend_requests' THEN a:=NEW.sender_id; b:=NEW.receiver_id;
 ELSIF TG_TABLE_NAME='friendships' THEN a:=NEW.user_a; b:=NEW.user_b;
 ELSIF TG_TABLE_NAME='event_share_tokens' THEN
  IF NEW.target_email_lookup_hash IS NULL THEN RETURN NEW; END IF;
  SELECT id INTO b FROM users WHERE email_lookup_hash=NEW.target_email_lookup_hash;
  IF b IS NULL THEN RETURN NEW; END IF;
  SELECT owner_user_id INTO a FROM events WHERE event_id=NEW.event_id;
 ELSE
  SELECT owner_user_id INTO a FROM events WHERE event_id=NEW.event_id; b:=NEW.user_id;
 END IF;
 PERFORM pg_advisory_xact_lock(hashtextextended(LEAST(a,b)||':'||GREATEST(a,b),0));
 IF fiestaaa_contact_blocked(a,b) THEN RAISE EXCEPTION 'contact_unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
