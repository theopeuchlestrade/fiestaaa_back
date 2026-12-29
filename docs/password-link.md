# Add a password to a provider account

The feature is off by default. Before enabling it, complete the operator access inventory, approve the recovery scenarios, and test delivery to a synthetic private relay through the configured sender. Set `FIESTAAA_PASSWORD_LINK_ENABLED=true` only for an approved rollout. The server uses the existing invitation mail configuration. A missing key or sender disables linking.

## Client flow

1. Obtain the current `public_id` and email from `GET /me`. Use the same authenticated session throughout. `GET /me/login-methods` returns `{"password_enabled":false,"can_add_password":true}` for an eligible account. This describes eligibility only. The server checks freshness on each mutation.
2. Require a direct Apple or Google login within 15 minutes. A refreshed session, a migrated bearer, and a password session never supply this proof. The window starts at the provider's verified issuance time (`iat`). Google web access tokens without `iat` in the tokeninfo response still allow sign-in, but cannot authorize linking. An access-token-only client cannot complete enrollment in this case. Use the same Google identity with a client providing a recent ID token or follow the support path below. Retrying the same credential cannot renew the proof.
3. Send JSON `{"public_id":"00000000-0000-4000-8000-000000000001"}` to `POST /me/password-link/request`. Supply the account ID displayed when starting the flow to detect cookie changes across tabs. Expect HTTP 202 and `{"status":"verification_requested"}`. The server selects the stored mailbox, including any Apple relay. No client-supplied recipient is accepted. Delivery is not guaranteed by provider acceptance.
4. Send that same `public_id`, the eight ASCII digits as a string in `code` and the new `password` to `POST /me/password-link/confirm`. The password must have 12–1024 UTF-8 bytes, upper and lower case, an ASCII digit and a symbol, with no control characters. Keep both inputs out of logs, URLs, analytics and persistent client storage.
5. On HTTP 200 and `{"status":"password_linked"}`, clear local credentials and sign in again using the email or handle and the password. The account ID, memberships and provider identity survive. The server clears the web cookie and increments the session version, invalidating all existing access and refresh credentials. See [mobile sessions](mobile-sessions.md).

Requests are limited by remote address and account. A resend after 60 seconds replaces the previous challenge. Each challenge expires after ten minutes, permits five guesses and is bound to the exact session, account and mailbox. The shorter remaining lifetime of the provider proof also applies. PostgreSQL stores a keyed digest of the code. Concurrent redemption can commit only once.

| HTTP | Sanitized response | Action |
| --- | --- | --- |
| 400 | `{"error":"weak_password","details":null}` | Correct the password. |
| 400 | `{"error":"invalid_or_expired_proof","details":null}` | Check the latest message or restart verification. |
| 401 | `{"error":"revoked_token","details":null}` | Discard the old session. |
| 403 | `{"error":"recent_login_required","details":null}` | Sign in directly with the original provider and request a new code. |
| 409 | `{"error":"method_unavailable","details":null}` | Reload the current account and its methods. |
| 429 | `{"error":"rate_limited","details":null}` | Wait before retrying. |
| 503 | `{"error":"recovery_unavailable","details":null}` | Leave the current login method intact. Retry later. |

## Without an active session

Use the original provider first. A known provider and subject identify the account even if the provider omits the email. A different subject presenting an existing email receives generic HTTP 401 `invalid_credentials`. The server never attaches it by email. Password reset remains limited to accounts already eligible for password login. It returns the same HTTP 202 for unknown, suspended and provider-only accounts, with existing throttles.

If the provider or private relay is inaccessible, use the published support contact. Acknowledge requests uniformly, throttle duplicate cases by requester, and keep only a case reference, timestamp and decision in restricted support records. Do not disclose whether the account exists, request codes or passwords, or accept an email match, event details or screenshots as proof. Direct the requester to recover their original provider access and restore relay forwarding. Require a fresh provider login and successful mailbox verification before linking. If either proof remains unavailable, escalate to the designated account owner for review and leave access unchanged. There is no manual merge, reset override or suspension bypass.

## Rollback and validation

Unset the flag on all API instances and restart them. New requests and confirmations stop, while verified passwords, existing provider identities and account data remain intact. Keep additive migration 016 in place. Allow outstanding codes to expire before re-enabling.

Run the authenticated and recovery integration tests against an isolated test database with `cargo test --locked --test auth --test mobile_sessions --test store_beta -- --test-threads=1`. The tests use synthetic provider keys and a loopback mailbox, without sending real mail.
