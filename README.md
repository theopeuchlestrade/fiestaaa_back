# Rust lines coverage

Commit: `d9e69087637e07c659fc539410169170521d0ae3` · 2026-12-29T22:32:43.421Z

| Measure | Covered / total | Coverage | Enforced / target |
|---|---:|---:|---:|
| Raw collector | 10952/13824 | 79.22% | — |
| Application | 10952/13824 | 79.22% | 75% / 75% |
| authentication-sessions | 1910/2270 | 84.14% | 80% / 80% |
| permissions-participation | 1538/1868 | 82.33% | 80% / 80% |
| recovery-deletion | 296/318 | 93.08% | 80% / 80% |
| notifications-qr | 1371/1635 | 83.85% | 80% / 80% |

Patch: **not-requested**.

Result: **passed**.


## Largest uncovered areas

- `src/routes/events/items.rs`: 304 uncovered collector lines (41.76%)
- `src/routes/auth.rs`: 276 uncovered collector lines (80.22%)
- `src/routes/carpools.rs`: 269 uncovered collector lines (71.04%)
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
- `src/notifications.rs`: 65 uncovered collector lines (90.96%)
- `src/main.rs`: 63 uncovered collector lines (0.00%)

## Eligible sources absent from measurement

- `src/repositories/mod.rs`
- `src/routes/realtime.rs`

## Platform sources not measured

None.

## Documented exclusions

None.

Coverage does not certify native providers, physical devices or store delivery.

[Source CI](https://github.com/theopeuchlestrade/fiestaaa_back/actions/runs/52627289444)
