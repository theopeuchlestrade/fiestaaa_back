# Account-free group responses

An organizer may collect unverified attendance answers from multiple people with a shared link. Anyone with the link can submit a new answer. The API cannot verify a person's name, deduplicate people, or guarantee that a forwarded link stays within a group. Confirmation is an organizer decision about the reply only. It never grants membership or access to the event address, contact list, expenses or polls. Continue to use the existing single-use personal and email-bound links for membership.

## Opt-in and organizer workflow

The server flag `FIESTAAA_GROUP_LINKS_ENABLED` defaults to false. Set it to `true` only for an approved rollout. With the feature enabled, an authenticated event owner explicitly creates a link. An ordinary participant, another organizer or an administrator without ownership cannot manage it.

| Method and path | Contract |
| --- | --- |
| `POST /events/{event_id}/group-link` | Send `{"label":"Picnic","date":"2030-07-14","capacity":8,"ttl_hours":48}`. HTTP 201 supplies a new secret `token` and `expires_at` in UTC Unix seconds. Each call rotates the secret, including changes to limits. |
| `GET /events/{event_id}/group-link` | Returns active state, approved label and date, capacity, occupied places and expiry. The secret cannot be retrieved. An event never configured gives 404. |
| `DELETE /events/{event_id}/group-link` | HTTP 204 revokes sharing and correction rights immediately. Repeating is safe. |
| `GET /events/{event_id}/group-responses` | Returns only response IDs, unverified names, attendance and decisions across rotations. Show them separately from members and render names as plain text. |
| `POST /events/{event_id}/group-responses/{response_id}/review` | Send `{"decision":"confirmed"}` or `{"decision":"dismissed"}` for a pending answer. HTTP 204 also acknowledges an identical retry. The decision is final and blocks corrections. |

Choose a public label of 1–80 characters without private details. The server requires the explicit date to match the event date. The lifetime is 1–720 hours, capped at the earlier of event start and the end of the invitation deadline in the event's time zone. These limits are rechecked on access. Owner decisions remain available until the event cutoff, even after revocation or expiry. Never retry a creation automatically. If the owner loses the creation response, check the settings and explicitly rotate before sharing again.

Capacity is 1–500 **yes** replies across link generations, independent of personal invitations. A pending or confirmed yes occupies one place. A no occupies none. Changing yes to no or dismissing a pending yes releases its place. A full event still accepts no replies. Converting no to yes requires a free place. The server rejects a lower limit than the current occupancy. An additional storage ceiling of 2,000 total replies per event includes no and dismissed answers. Rotation preserves every reply and its capacity effect. Writers lock the event row and recheck the link and occupancy after waiting, so simultaneous requests cannot claim the last place twice.

## Guest client and privacy

Deliver the secret in a fragment of the first-party guest page planned at `/i#<link-secret>`. Treat this as a client contract. The API does not host that page. Read the fragment into memory and clear it from history before telemetry or loading other resources. Do not send secrets in paths, queries, referrers, analytics, screenshots or logs. Avoid third-party scripts, preloaders and service worker caching. Set private no-store, no-referrer and noindex on the guest page. API responses include `Cache-Control: private, no-store`, `Referrer-Policy: no-referrer` and `X-Robots-Tag: noindex, nofollow, noarchive`. Crawlers performing GET cannot create or modify any answer.

Use JSON bodies without account credentials. Submit only after deliberate user action.

1. `POST /group/preview` with `token` returns only the approved label and date. It consumes no invitation or place.
2. Generate a fresh random UUIDv4 `request_id` for each person. Send `token`, `request_id`, `name` (1–60 characters) and boolean `attending` to `POST /group/respond`. HTTP 201 returns `response_id` and a secret `correction_token`. An identical retry with the same request ID returns the same receipt and HTTP 200 while the answer remains pending and unchanged. Reuse the original request ID on a network timeout. Never derive it from a name.
3. For one correction, send the original `token`, `response_id`, `correction_token`, replacement `name` and `attending` to `POST /group/correct`. HTTP 204 acknowledges success or an identical retry. A failed capacity check does not spend the correction. A receipt cannot update a different reply. Review, rotation, revocation or closure ends the right.

Keep request IDs and receipts private, preferably in memory or per-tab session storage until correction or expiry. Clear the request ID after receiving a receipt. After losing browser state the guest cannot recover or edit a reply by name. Ask the organizer to dismiss a pending duplicate before submitting anew. Never imply success after an ambiguous failure.

| HTTP | Meaning and recovery |
| --- | --- |
| 400 | Invalid JSON, unexpected fields, invalid name, request ID or limits. Correct the input. |
| 401 / 404 | Organizer sign-in required, inaccessible resource, or creation disabled. |
| 409 | `group_full`, `response_changed`, `correction_used`, `capacity_below_usage`, `review_unavailable` or `event_closed_or_changed`. Refresh the relevant state. |
| 410 | `group_unavailable` covers unknown, revoked, expired, disabled or closed access and invalid receipts. |
| 429 | Wait for the invitation limit window. Each public operation has its own bucket per remote address. Defaults are ten calls per five minutes. Shared networks share the bucket. |

## Storage and rollback

Additive migration 017 adds `event_group_links` and `event_group_responses`, eligibility views and an event update trigger. The database stores encrypted names and labels, hashed capabilities and no guest account, email or IP in these tables. Replies stay with the event. Moving the event to trash immediately revokes the link. Restoring it requires explicit rotation. A date change revokes sharing, and an ownership transfer removes earlier group data. Permanent deletion cascades to both tables. Normal cleanup trashes ended events after seven days and purges them after another thirty days by default.

To roll back, unset the flag and restart all API instances. Creation, rotation, guest reads, submissions and corrections stop. Owners can still inspect, review and revoke existing records. Revoke any previously shared links before re-enabling if they must stay disabled. Preserve the migration and all personal invitation flows.

Validate against isolated PostgreSQL with `cargo test --locked --test invitations -- --test-threads=1`. See the [versioned OpenAPI document](../openapi.json) for request and response schemas.
