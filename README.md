# Rust lines coverage

Commit: `74f3252aa4356733564c52117783cf80958522fe` · 2026-12-18T16:25:08.337Z

| Measure | Covered / total | Coverage | Enforced / target |
|---|---:|---:|---:|
| Raw collector | 10571/13447 | 78.61% | — |
| Application | 10571/13447 | 78.61% | 75% / 75% |
| authentication-sessions | 1859/2238 | 83.07% | 80% / 80% |
| permissions-participation | 1538/1868 | 82.33% | 80% / 80% |
| recovery-deletion | 93/103 | 90.29% | 80% / 80% |
| notifications-qr | 1284/1546 | 83.05% | 80% / 80% |

Patch: **not-requested**.

Result: **passed**.


## Largest uncovered areas

- `src/routes/events/items.rs`: 304 uncovered collector lines (41.76%)
- `src/routes/auth.rs`: 298 uncovered collector lines (78.31%)
- `src/routes/carpools.rs`: 269 uncovered collector lines (70.86%)
- `src/routes/invitations.rs`: 251 uncovered collector lines (78.58%)
- `src/routes/events/polls.rs`: 167 uncovered collector lines (67.38%)
- `src/routes/events/mod.rs`: 165 uncovered collector lines (78.79%)
- `src/routes/events/core.rs`: 155 uncovered collector lines (81.70%)
- `src/routes/items.rs`: 118 uncovered collector lines (61.06%)
- `src/routes/qr_codes.rs`: 111 uncovered collector lines (71.39%)
- `src/cleanup.rs`: 98 uncovered collector lines (17.65%)
- `src/routes/users.rs`: 94 uncovered collector lines (74.18%)
- `src/routes/events/expenses.rs`: 88 uncovered collector lines (81.67%)
- `src/routes/events/address.rs`: 72 uncovered collector lines (75.59%)
- `src/notifications.rs`: 65 uncovered collector lines (90.17%)
- `src/main.rs`: 62 uncovered collector lines (0.00%)

## Eligible sources absent from measurement

- `src/repositories/mod.rs`
- `src/routes/realtime.rs`
- `src/state.rs`

## Platform sources not measured

None.

## Documented exclusions

None.

Coverage does not certify native providers, physical devices or store delivery.

[Source CI](https://github.com/theopeuchlestrade/fiestaaa_back/actions/runs/50336749277)
