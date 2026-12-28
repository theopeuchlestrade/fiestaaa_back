# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.0] - 2026-12-28

### Added

- Accept Firebase Installation IDs (FID) for push device registration: `user_devices.token_kind`, an optional `kind` field on `POST /me/devices` and `POST /me/devices/refresh`, and FCM v1 direct-send addressing via `message.fid` (#273).

### Fixed

- Fix block guard bypass on invitation status update (#269).

### Security

- Fix 9 low-severity security findings from Sunfire Review (#270).

### Changed

- Bump the cargo-dependencies group with 7 updates and taiki-e/install-action from 2.90.19 to 2.91.3 (#271, #272).

## [0.6.5] - 2026-12-16

### Security

- Update the `rsa` crate to 0.10.0 for RUSTSEC-2023-0071 (Marvin Attack timing sidechannel), resolving Dependabot alert #5. The crate is only a dev-dependency. Test RSA key generation now uses the 0.10 API.
- Restrict Apple signing key requests to the expected endpoint and reject redirects.
- Limit avatar deletion to canonical UUID v4 JPEG filenames in the configured upload directory.
- Require Secure session cookies when signing in and out, except for local HTTP development on localhost, 127.0.0.1 or ::1.
- Remove participant identifiers from carpool creation, join and departure logs.
- Generate a random dummy password for missing accounts and fresh test credentials for each integration test binary.
- Upgrade Debian `login` and `passwd` in the runtime image to address CVE-2026-150246.

## [0.6.4] - 2026-12-15

### Security

- Update glibc and util-linux packages in the Debian runtime image.

### Changed

- Refresh Rust dependencies, including Actix Web 4.22.0, and update the Rust builder image to 1.100.1.
- Update the CI installer for dependency auditing and coverage to 2.90.19.

## [0.6.3] - 2026-12-07

### Security

- Update serde_json to 1.0.157 for RUSTSEC-2026-0649 and RUSTSEC-2026-0650.
- Refresh the TLS and HTTP dependency chains, including Rustls, Quinn, Actix and the Debian runtime security packages.

### Dependencies

- Use the AWS-LC provider for Rustls and upgrade jsonwebtoken to 12.
- Replace Chrono with time and Jiff, preserving the existing API payloads and database schema.
- Refresh SQLx, Redis, Actix and the Rust container builder.

## [0.6.2] - 2026-11-02

### Dependencies

- Update Actix Web to 4.18.1, Redis to 1.8.0, Sentry to 0.49.5 and UUID to 1.29.0 while preserving the existing API and database schema.
- Update the CI tool installer to 2.88.1.

## [0.6.1] - 2026-10-28

### Security

- Use AWS-LC for production JWT cryptography and remove the vulnerable crypto-bigint dependency chain.
- Refresh Rust dependencies and pinned container images, including ctutils 0.4.4.

## [0.6.0] - 2026-10-21

### Added

- Add renewable native sessions with one-hour access tokens, rotating refresh credentials, a 90-day inactivity limit and a one-year maximum lifetime. Existing valid native sessions can upgrade without another login.
- Keep refresh credentials hashed for lookup and encrypted at rest, serialize concurrent renewal and support retries after a lost response. Add the mobile session database migration and expiry cleanup.

### Dependencies

- Build and check with Rust 1.99.1, retain Tokio on its maintained 1.53 LTS branch, and align local/CI database images with supported production versions.

### Fixed

- Allow mobile users to renew expired access without signing in every 24 hours, while enforcing logout, password-reset revocation and account suspension.
- Give independently issued access tokens unique identifiers so revoking one session does not affect another device logged in during the same second.
- Start production with its restricted database role without requiring schema creation privileges.
- Bound HTTP fixture shutdown in geocoding tests that intentionally leave rejected response bodies unread.

## [0.5.2] - 2026-10-16

### Security

- Require rustls 0.23.46 to address newly published RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348 and RUSTSEC-2026-0349 advisories.

### Fixed

- Restrict poll alerts to accepted guests other than the author, recheck queued participation, and add redacted push delivery diagnostics without claiming phone presentation.

## [0.5.1] - 2026-10-13

### Dependencies

- Update Tokio, UUID, container base image digests and CI installation tooling.

### Changed

- Expand isolated behavioral coverage and enforce 75% application source coverage, 80% for critical groups and changed executable lines, with GitHub-native reports and guarded badge publication.

### Fixed

- Update the transitive quinn-proto dependency to 0.11.18 to address current RustSec advisories.

- Exclude the author of an event update from its push notifications while preserving notifications to other members and realtime updates.

## [0.5.0] - 2026-10-09

### Security

- Install the Debian Perl runtime security update rather than retaining the older package from the pinned base image.

- Capture encrypted account, moderation and Apple revocation decisions transactionally for controlled recovery from older backups.

- Require rustls 0.23.45 to address RUSTSEC-2026-0285 (TLS 1.3 encryption-level boundary validation).

### Fixed

- Bound and cache explicit address searches, with a shared Redis gate and cooldown to respect provider capacity across API workers.

- Release reserved quantities and remove personal brings when deleting an account, preserving other participants’ contributions.

- Return a clear forbidden response when a direct invitation is rejected by a contact block.

- Install the current Debian PCRE2 runtime security update when building the container.

- Allow recipients of active pending invitations to read event details before accepting, while keeping collaborative content restricted to accepted members.

### Added

- Added single-use password recovery and server-side session invalidation.
- Added encrypted Apple deletion credentials, retryable revocation and Android callback.
- Added private reports, bilateral contact blocking and administrative moderation, with additive migration 011.

## [0.4.0] - 2026-09-07

### Added
- Added event name search, upcoming/invitation/owned/past filters and chronological pagination across accessible events.
- Added versioned search-bound cursors while preserving legacy numeric pagination and API response formats.

### Fixed
- Reconnected realtime subscriptions after Redis interruptions.
- Serialized concurrent poll vote replacements to preserve vote consistency.

## [0.3.1] - 2026-09-05

### Fixed
- Preserved verification of existing password hashes when migrating to Argon2 0.6.
- Removed the unused server HTTP/2 feature and upgraded outbound HTTP/2 dependencies to address RUSTSEC-2026-0258.
- Replaced withdrawn chacha20 and DER parser dependency releases.

### Dependencies
- Updated Rust dependencies, Rust and Debian container images, and CI actions.

## [0.3.0] - 2026-07-29

### Added
- Published a versioned OpenAPI document and verify it against the generated
  backend contract in CI.
- Added stable public invitation identifiers while retaining the deprecated
  email-based flow for one mobile compatibility window.

### Changed

- Expand isolated behavioral coverage and enforce 75% application source coverage, 80% for critical groups and changed executable lines, with GitHub-native reports and guarded badge publication.
- Bounded production pagination to 50 items by default and 100 maximum.
- Made pending registrations idempotent until their verification token expires
  and strengthened production registration validation.
- Made notification deduplication expire according to its configured TTL and
  purge completed outbox entries after their retention window.

### Fixed
- Made Redis rate limiting and notification deduplication atomic so keys cannot
  be left without an expiration after an interrupted operation.
- Rejected carpool creation for completed events and stopped returning empty
  HTTP 200 responses when event or expense SQL operations fail.

### Dependencies
- Updated Rust dependencies, the Rust and Debian container images, and GitHub
  Actions pins.

## [0.2.1] - 2026-07-13

### Added
- Added per-request identifiers to API responses, access logs, and Sentry
  reports so production failures can be correlated without exposing database
  details to clients.

### Changed
- Bounded client-version Prometheus labels to a fixed set of buckets to prevent
  attacker-controlled metric cardinality growth.
- Validated positive cleanup, refresh, notification, pagination, and rate-limit
  settings at startup so invalid runtime configuration fails fast.
- Enforced a 58 percent backend line-coverage floor in CI.

### Dependencies
- Updated the Rust builder image, Cargo dependencies, and Docker build GitHub
  Actions.

## [0.2.0] - 2026-07-01

### Added
- Added a durable FCM push outbox with recipient-level deduplication, bounded
  delivery concurrency, retry backoff, terminal failure handling, and delivery
  metrics.
- Added timezone-aware event lifecycle fields, owner trash and restore
  endpoints, automatic archival, and delayed permanent deletion.
- Added cursor pagination for events, invitations, friends, friend requests,
  expenses, and carpools.

### Changed
- Centralized authenticated request identity, active-user validation, and event
  access checks.
- Applied keyset pagination defaults of 50 items, with a maximum of 100, and
  added client adoption metrics.
- Added an OpenAPI contract snapshot and a CI coverage regression guard.
- Moved avatar decoding and resizing off the async request executor.

### Fixed
- Made carpool creation, joining, leaving, seat accounting, and deletion
  transactional and safe under concurrent requests.
- Prevented a user from participating in multiple carpools for the same event
  and replaced carpool N+1 reads with grouped queries.
- Made event start and effective end instants safe across timezone and daylight
  saving transitions.

### Dependencies
- Updated the pinned Rust container image.

## [0.1.3] - 2026-06-24

### Dependencies
- *(deps)* Bump the cargo-dependencies group with 4 updates.
- *(deps)* Bump actions/checkout from 6.0.3 to 7.0.0.

### Fixed
- *(auth)* Require explicit bearer token responses (#133).

### Internal
- Use standard Apple OAuth session expiry (#134).
- Refresh pending registration verification links (#135).

## [0.1.2] - 2026-06-20

### Added
- Completed OpenAPI route coverage for the remaining backend endpoints.

### Changed
- Aligned the backend CI PostgreSQL service version with the supported test
  matrix.

### Fixed
- Returned structured backend configuration validation errors instead of
  discarding the underlying validation failure.

## [0.1.1] - 2026-06-17

### Added
- Added backend coverage reporting to CI.
- Added invitation lookup indexes for faster invitation queries.
- Added Docker image vulnerability scanning to the backend CI pipeline.

### Changed
- Made the database pool size configurable.
- Required an explicit test database URL for backend integration tests.
- Hardened backend maintenance paths and open-source maintenance automation.
- Updated backend dependencies, CI actions, Rust, and Debian base image pins.

### Fixed
- Removed QR route row unwraps so missing rows are handled without panics.

## [0.1.0] - 2026-06-05

Initial public-readiness baseline for the Fiestaaa backend.

### Added
- Added brand/assets, code of conduct, support, and governance policies for
  public contribution readiness.
- Added full email/password authentication with registration, email verification, registration completion, login, logout, token revocation, and account deletion.
- Added OAuth authentication support for configured Google and Apple providers.
- Added user APIs for `/me`, handle availability checks, handle updates, avatar uploads, and avatar media serving.
- Added event management APIs for creation, listing, retrieval, replacement, patch updates, deletion, address lookup, feature configuration, and share-link flows.
- Added event feature support for carpools, polls, item lists, ticketing, shared playlists, payment links, and shared expenses.
- Added invitation flows by handle or email, invitation responses, personal invitation listing, owner-side invitation management, and participant-list privacy protections.
- Added recipient-bound email invitation links for guests who are not registered yet.
- Added friend management APIs for search, friend requests, accept/decline actions, friend listing, and removal.
- Added carpool APIs for creation, update, deletion, joining, leaving, duplicate-participation prevention, seat tracking, and sorted listings.
- Added global item catalog management plus event item attachment, custom event items, reservations, and contribution tracking.
- Added event poll creation, voting, listing, and deletion.
- Added shared expense APIs for listing, creation, deletion, balance summaries, and settlement suggestions.
- Added QR check-in flows for guest QR generation, owner scanning, token validation, check-in recording, and scan statistics.
- Added admin CRUD APIs for payment providers and payment-link validation.
- Added device registration, refresh, and revocation endpoints for web/mobile push notifications.
- Added realtime ticket issuance and WebSocket support for event, item, and invitation updates.
- Added health and Prometheus metrics endpoints, including user activity metrics.
- Added OpenAPI/Swagger documentation wiring for the public API surface.
- Added a local user creation helper for development and support workflows.
- Added Docker Compose support for local development with PostgreSQL and Redis.
- Added Dockerfile support for public API image builds.
- Added backend CI jobs for formatting, linting, integration tests with PostgreSQL, dependency auditing, and production container builds.

### Changed
- Changed the package version baseline to `0.1.0` for the first public release.
- Changed backend CI to run the full suite with `cargo test --locked --all-targets --jobs 1 -- --test-threads=1`.
- Changed production configuration to support `TRUST_PROXY_HEADERS=true` behind Traefik or another reverse proxy.
- Pinned the Rust builder and Debian runtime base images used for production Docker builds.

### Security
- Protected emails, addresses, coordinates, and sensitive event identifiers with database encryption.
- Hardened payment-link and playlist validation to reject local, private, and otherwise unsafe targets.
- Enabled trusted proxy header handling in production so rate limiting, logs, and client metadata can use forwarded values safely.
- Fixed event patch handling so omitting a field and explicitly setting it to `null` are treated differently for clearable fields.
- Added configurable rate limits for authentication and invitation flows.
- Added bearer-token protection for Prometheus metrics.
- Added secret scanning, security policy, dependency review, provenance attestation, and public-opening documentation for open-source readiness.
