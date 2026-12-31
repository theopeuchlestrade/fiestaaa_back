# Rust lines coverage

Commit: `cfd84bd2577074a868f2c66c0524994e58490f4f` · 2026-12-31T14:59:53.873Z

| Measure | Covered / total | Coverage | Enforced / target |
|---|---:|---:|---:|
| Raw collector | 11542/14392 | 80.20% | — |
| Application | 11542/14392 | 80.20% | 75% / 75% |
| authentication-sessions | 1914/2274 | 84.17% | 80% / 80% |
| permissions-participation | 1899/2231 | 85.12% | 80% / 80% |
| recovery-deletion | 296/318 | 93.08% | 80% / 80% |
| notifications-qr | 1565/1824 | 85.80% | 80% / 80% |

Patch: **not-requested**.

Result: **passed**.


## Largest uncovered areas

- `src/routes/events/items.rs`: 304 uncovered collector lines (41.76%)
- `src/routes/auth.rs`: 276 uncovered collector lines (80.22%)
- `src/routes/carpools.rs`: 269 uncovered collector lines (71.04%)
- `src/routes/invitations.rs`: 250 uncovered collector lines (78.67%)
- `src/routes/events/mod.rs`: 165 uncovered collector lines (78.79%)
- `src/routes/events/polls.rs`: 157 uncovered collector lines (69.34%)
- `src/routes/events/core.rs`: 155 uncovered collector lines (81.70%)
- `src/routes/items.rs`: 118 uncovered collector lines (61.06%)
- `src/routes/qr_codes.rs`: 111 uncovered collector lines (71.39%)
- `src/cleanup.rs`: 98 uncovered collector lines (17.65%)
- `src/routes/users.rs`: 94 uncovered collector lines (74.18%)
- `src/routes/events/expenses.rs`: 87 uncovered collector lines (81.88%)
- `src/notifications.rs`: 76 uncovered collector lines (91.59%)
- `src/routes/events/address.rs`: 72 uncovered collector lines (75.59%)
- `src/main.rs`: 63 uncovered collector lines (0.00%)

## Eligible sources absent from measurement

- `src/repositories/mod.rs`
- `src/routes/realtime.rs`

## Platform sources not measured

None.

## Documented exclusions

None.

Coverage does not certify native providers, physical devices or store delivery.

[Source CI](https://github.com/theopeuchlestrade/fiestaaa_back/actions/runs/52985587391)
