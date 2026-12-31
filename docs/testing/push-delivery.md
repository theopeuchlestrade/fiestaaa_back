# Push delivery diagnostics

`notification_outbox.status = sent` is a terminal processing state retained for compatibility. It does not prove that a phone displayed an alert. A no-device attempt, retired invalid token or legacy HTTP acknowledgement may also complete processing.

## Reading evidence

- `push_attempt`: outbox ID, bounded kind, attempt number, active device count and outcome.
- `no_active_device`: no provider call occurred.
- `provider_accepted`: provider acceptance was observed; phone presentation remains a separate check.
- `provider_http_acknowledged`: legacy HTTP success without a positive per-device result.
- `invalid_device`: the provider retired a token; no display is claimed.
- `provider_rejected`: this attempt failed and follows the existing retry policy.
- `push_retry`: retry/dead state and attempt number; no notification text or tokens.
- `not_configured` and `throttled`: transport skipped without claiming delivery.

Never record tokens, notification contents, provider response snippets or account credentials when collecting diagnostic evidence. Mixed device outcomes can require retry under the existing policy; individual provider acceptance is not a display receipt.

## Browser push v1

The [versioned fixture](../../tests/fixtures/web-push-v1.json) is exactly the FCM `message.data` object. All values are strings. An HTTP v1 message contains that object and one address, `token` for a registration token or `fid` for a Firebase Installation ID. Neither address appears in the data. There is no notification block, URL, title, body, account identifier, invitation secret, poll question or free-form metadata. The receiver supplies generic localized text.

| Destination | Producer | Authorized navigation |
| --- | --- | --- |
| `event` | `invite_received`, `invite_response`, `poll_created`, `event_updated` | Additional `event_id` is a canonical decimal string from 1 through 9007199254740991. Build the same-origin `/events/{id}` path only after checking access. |
| `friends` | `friend_request`, `friend_response` | Same-origin `/friends` after authentication. No extra fields. |
| `home` | Unknown source kind or unusable event ID | Same-origin `/`. No extra fields. |

The producer accepts integer event IDs from the outbox. The receiver must validate the exact schema, version `1`, UUIDv4 identifiers and destination. Drop unknown versions, extra fields, invalid IDs or absent session state. Only use same-origin paths constructed by the application. Do not copy data into a URL or accept a message-supplied link. On click, recheck the active binding and expiry before focusing or opening a same-origin app window. After loading the current session, verify access again. Use the safe home screen if a member destination is missing, rejected or revoked. Discard navigation on logout or account mismatch.

For [Firebase web delivery](https://firebase.google.com/docs/cloud-messaging/web/receive-messages), the visible app owns one foreground alert. In the background the messaging worker alone calls `showNotification`. Register the click listener before Firebase. Claim the pair `web_binding` and `notification_id` atomically across tabs and worker before showing anything, and close outstanding alerts on sign-out. Ignore duplicate, expired and mismatched messages even during a cold start. A browser may independently display a generic notice when a push event does not produce a visible alert. Record that separately from a Fiestaaa alert.

### Session and device lifecycle

1. Deploy additive migration 018 and compatible API and outbox workers before enabling opted-in web clients. The migration stores a random logical notification UUID per outbox row and nullable browser binding, authenticated session hash, session version and expiry per device. Enable `FIESTAAA_WEB_PUSH_V1_ENABLED=true` only with the HTTP v1 transport configured. Keep subscription prompts independently gated until a compatible page and worker are active. Older servers can ignore new JSON fields.
2. On deliberate opt-in, generate a fresh random UUIDv4 `web_binding` per browser login. Send it in authenticated `POST /me/devices` alongside `platform=web`, the device identifier in `token`, and the matching `kind`. Only mark active after HTTP 200 `saved`. Use the expiry in `GET /me` (`exp`, Unix seconds). The binding is opaque correlation data, never proof of authorization.
3. On identifier rotation use `POST /me/devices/refresh` with `old_token`, `new_token`, matching new `kind`, `platform=web` and the same binding and session. HTTP 200 `refreshed` atomically disables the old identifier. Reject malformed, native or mismatched bindings. HTTP 503 `web_push_unavailable` means the v1 switch or transport is unavailable. Do not retry without a binding or claim delivery is active.
4. On opt-out or logout, clear the local binding, deduplication state and pending navigation immediately. Send `POST /me/devices/revoke` with `token` before ending the authenticated session. Also unregister from messaging. The server filters bound devices at dispatch on JWT expiry, logout revocation, session version change, account suspension or explicit device removal. In-flight messages may already have left the server. Always recheck in the browser.
5. On a new login use a new binding and registration. The server rejects a device belonging to a different account with HTTP 403, even after removal. [FCM unregistration does not rotate the installation ID](https://firebase.google.com/docs/cloud-messaging/migrate/tokens-to-fids). If supported, explain the impact and obtain consent before resetting the Firebase installation and registering a new identifier. Otherwise keep reminders off and offer help or another browser profile. Never transfer ownership automatically.

### Retry, rollback and measurement

An outbox retry retains the same `notification_id`. An expired deduplication key reused for a new logical notification receives a new ID. Existing retry limits and row-level processing remain in force. Partial success can redeliver to an already accepted device. HTTP v1 retirement requires a structured FCM `UNREGISTERED` detail on 404. A generic 404, arbitrary response text and `INVALID_ARGUMENT` do not establish device retirement. Follow the [FCM error reference](https://firebase.google.com/docs/cloud-messaging/error-codes) when investigating payload or configuration failures.

To roll back, turn off the web prompt and unset the server flag on every worker and API instance. Keep the migration and binding-aware code. Legacy unbound web and native devices retain their existing payloads. Bound devices skip delivery while paused and never fall back to a potentially sensitive classic alert. An all-paused row completes without provider delivery. Skipped alerts have no automatic replay. Revocation still works. After restoring the gate and compatible receiver, active unexpired bindings are eligible again. Retry failed registration with the current session, or create a fresh binding after a new login.

The authenticated metrics endpoint exposes `fiestaaa_push_deliveries_total{platform,outcome}`. Platforms are `web`, `android`, `ios` and `unknown`. Each eligible device contributes `attempt` before transport and one outcome among `provider_accepted`, `provider_rejected`, `provider_http_acknowledged` or `invalid_device`. `retry` counts target attempts when the outbox attempt number exceeds one. It can include a newly registered device. `web_paused` counts skipped targets without incrementing attempts. Do not sum these overlapping series or equate acceptance with presentation. Keep evidence to aggregate counts. Never export identifiers, bindings, message content or raw provider errors.

### Verification

Run `cargo test --locked --test coverage_provider_protocols --test notifications -- --test-threads=1` against isolated PostgreSQL and the unit tests for the fixture. The loopback provider covers web and native addressing, rejection, retries, rotation, logout, rollback and retirement. No live Firebase project is required.

| Manual test with a fictional account | Expected browser behavior |
| --- | --- |
| Android Chrome and iPhone Home Screen, visible | One in-app alert across visible tabs. |
| Background and cold start | One generic worker alert. A click focuses or opens a same-origin screen after authorization. |
| Removed invitation or deleted event | Safe home screen, no stale private content. |
| Logout, expired session, account switch or permission denied | No application alert or stale navigation. Track any browser-enforced notice separately. |
| Replayed delivery, refresh or opt-out | Replays suppressed, refreshed identifier eligible, removed device excluded. |

These browser trials remain unverified until observed on physical devices.

## Poll notification access

Poll creation queues push alerts only for guests with accepted invitations,
excluding the author. The outbox worker rechecks access before sending. If a
guest declines after the alert is queued, the worker does not send that guest
private poll content. Realtime updates continue to use their own authorization.

## Isolated iPhone reproduction

Use an isolated database/API, two fictional accounts and a separately provisioned QA app. Do not replay production notifications. Enable the QA app's APNs capability, install its matching Firebase client configuration and use authorized test push credentials. The existing email-only QA build with empty entitlements cannot validate real APNs presentation.

For each trial, create a fresh event to avoid the existing ten-minute invitation deduplication window. Send an invitation by the guest's handle from the creator account on a second client. Record app version/build, notification permission and app state, then correlate the outbox attempt with the provider result and actual phone alert. Never record the device token.

| Trial | Guest app state | Checks |
| --- | --- | --- |
| 1 | Foreground | Single alert, tap opens the pending invitation, creator receives no invitation alert |
| 2 | Background | System alert, tap opens the pending invitation |
| 3 | Terminated | System alert, cold-start tap resumes the pending invitation |

After acceptance, create a short-lived poll: the guest receives its alert, the creator receives none and authorized realtime clients still refresh. Repeat the invitation trials with permissions denied to distinguish system suppression from provider failure. Preserve the existing app unless an explicit installation choice authorizes replacement.

The unit/integration fixtures validate outbox behavior and Firebase requests, not iOS presentation. Keep this matrix unverified until the physical trials are actually observed.

## Observed QA results — 14 October 2026

A separately signed iOS QA app, version 0.7.0+9010, used the local isolated API, fictional creator and guest accounts, matching Firebase options and verified development APNs entitlements. The owner confirmed one notification and the correct invitation event with response actions in each state: foreground, background and force-closed/cold launch. Each corresponding server attempt reported one active device and `provider_accepted` on attempt 1. After accepting the invitation, the guest received one poll notification and could open the event and poll; the outbox contained only the accepted guest as recipient and no author row.

These observations validate the development APNs path for this QA frontend and corrected backend. They do not establish the root cause of the earlier production incident, validate the distributed TestFlight build, or reconstruct the production device registration at the time of that invitation. No frontend behavior change was needed for the reproduced scenarios. Permission-disabled presentation is documented separately when physically confirmed; provider acceptance alone never proves display.
