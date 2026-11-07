# WesClass Backend — Implementation Plan

**Project:** WesClass — Seoul urban event discovery, booking, and offline-capable gate management
**Role:** Backend Engineer (Rust + PostgreSQL)
**Plan date:** 2026-11-07
**Status:** Sprint 1 implementation complete in this repository; plan covers Sprints 2–5.

---

## 1. Product context

WesClass unifies three things that are currently fragmented for visitors in Seoul:

1. **Discovery** — official Seoul events ingested automatically from the Seoul Open Data Plaza
   `culturalEventInfo` API, enriched with weather risk from Open-Meteo.
2. **Booking** — one-tap booking with a simulated payment step (real payment gateways are explicitly
   out of scope) and a signed QR ticket.
3. **Gate management** — an event-day handler scans tickets with an Android CameraX client. The gate
   must keep working when the venue network is congested, then sync scans asynchronously.

Three roles drive access control:

| Role | Capabilities |
| --- | --- |
| `user` | Google/Firebase login, discover events, book/cancel, receive weather and cancellation alerts, show QR ticket |
| `organizer` | Create/publish/cancel events, track attendees, assign handlers to gates, broadcast cancellations |
| `handler` | View assigned events, fetch the offline verification key, scan/check-in tickets, sync offline scans |
| `admin` | Role administration, manual sync triggers, operational visibility |

---

## 2. Backend scope and boundaries

### In scope

- REST API for the Android client (Kotlin + Jetpack Compose).
- Firebase ID-token exchange and local JWT session issuance.
- PostgreSQL schema, migrations, constraints, and indexes.
- Seoul Open Data Plaza ingestion worker (idempotent upsert).
- Open-Meteo weather enrichment worker (event-time forecast + rain risk).
- Event cancellation broadcasts and notification outbox.
- Ed25519-signed, short-lived QR tickets that can be verified offline by the gate client.
- Idempotent offline scan synchronization.
- Simulated payment records (`payment_status`, simulated reference).
- Dev login for QA/demo when explicitly enabled.
- Tests, seed data, Docker/CI configuration, and API documentation.

### Out of scope (per proposal)

- iOS or web clients.
- Real payment gateway integration.
- Naver Map rendering (client-side SDK; backend only stores coordinates).
- Firebase Cloud Messaging credentials are optional; notifications are persisted and are pushed when
  FCM is configured.

---

## 3. Architecture

```
Android app (Kotlin/Compose)
        │  HTTPS / JSON, Bearer JWT
        ▼
┌─────────────────────────────────────────────────────────────┐
│  wesclass-backend (Rust, axum + tokio)                      │
│                                                             │
│  HTTP layer ── auth extractors (RBAC) ── handlers           │
│       │                                                     │
│  Services: bookings · tickets (Ed25519) · notifications     │
│            seoul sync · weather · FCM                       │
│       │                                                     │
│  sqlx (runtime queries)                                     │
└───────┬───────────────────────────────┬─────────────────────┘
        │                               │
  PostgreSQL 16+                 External APIs
  (events, bookings, tickets,    · Seoul Open Data Plaza
   scans, weather, outbox)       · Open-Meteo
                                 · Google securetoken JWKS
                                 · Firebase Cloud Messaging (optional)
```

**Background workers** run inside the API process (separate tokio tasks, safe to run in one replica):

| Worker | Default cadence | Behavior |
| --- | --- | --- |
| Seoul event sync | every 6 h, first run after 15 s | paginated fetch, hash-based external ID, upsert, sync-run audit |
| Weather refresh | every 30 min | upcoming events within 72 h, max 50/run, 3 h per-event cache, high-risk alerts |
| Notification dispatcher | every 15 s | claims up to 50 `pending` rows with `FOR UPDATE SKIP LOCKED`, sends FCM if configured, otherwise marks `skipped` |

Workers are disabled with `RUN_WORKERS=false` (tests, migrations-only jobs). Manual triggers exist under
`/api/v1/admin/*`.

---

## 4. Technical decisions

| Decision | Choice | Rationale |
| --- | --- | --- |
| Language/runtime | Rust 2024, tokio | Required by proposal; memory safety and high async throughput |
| HTTP framework | axum 0.8 | First-class tokio/tower integration, typed extractors, low overhead |
| DB access | sqlx 0.8, runtime queries | Async, compile-time-safe migrations, no ORM lock-in; runtime queries keep builds DB-free |
| DB | PostgreSQL 16+ | Required by proposal; transactional capacity control, partial indexes, `SKIP LOCKED` |
| Session auth | Firebase ID token → local HS256 JWT | Firebase handles Google OAuth; backend still validates tokens and enforces RBAC itself |
| Offline gate | Ed25519 signatures + short TTL + idempotent scan sync | Gate verifies ticket authenticity without network; sync resolves status conflicts |
| Push | Notification outbox + optional FCM HTTP v1 | Cancellation/weather alerts never lost if FCM is down or unconfigured |
| Deployment | Single stateless container + managed Postgres | Workers coordinate through DB locks; horizontally safe |
| API docs | Markdown contract + smoke script | Enough for the Android team; OpenAPI can be generated later without coupling code |

### Why Ed25519 for offline validation

The gate client downloads the **public key** while it still has connectivity (`GET /gate/events/{id}/config`).
Each QR token is a compact `base64url(payload).base64url(signature)` value with a short expiry. The handler
device can therefore verify that a ticket was issued by the backend with no network at scan time. Ticket
status (cancelled/refunded/already used) is reconciled when scans sync; duplicate scans are recognized by
both `client_scan_id` and ticket state. Private keys never leave the server.

---

## 5. Data model

```
users ─┬─ organizer_profiles
       ├─ bookings ─── tickets ─── scans
       ├─ push_tokens
       └─ notifications
events ─┬─ bookings
        ├─ tickets
        ├─ weather_snapshots (1:1 latest)
        ├─ gate_assignments
        └─ scans
sync_runs (operational audit)
```

Key invariants enforced in PostgreSQL, not only in application code:

- One **active** booking per user/event: partial unique index `WHERE status <> 'cancelled'`.
- One ticket per booking (`UNIQUE booking_id`).
- One scan per `client_scan_id` (offline sync idempotency).
- Capacity is checked under `SELECT … FOR UPDATE` on the event row.
- Only `published` events are publicly visible and bookable.
- Imported events are unique on `(external_source, external_id)`.
- All timestamps are `timestamptz`; event times are interpreted in Asia/Seoul (UTC+9, no DST).

---

## 6. API surface

Base path: `/api/v1`. Auth: `Authorization: Bearer <jwt>` unless marked public.

### Public / discovery

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/health`, `/ready` | liveness / DB readiness |
| GET | `/events` | filter by `q`, `district`, `category`, `is_free`, `from`, `to`; sort/paginate |
| GET | `/events/{id}` | detail with capacity and latest weather |
| GET | `/events/{id}/weather` | latest forecast snapshot and rain risk |
| GET | `/meta/filters` | distinct districts/categories for filter UI |

### Auth and profile

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/auth/firebase` | exchange Firebase ID token for WesClass JWT |
| POST | `/auth/dev` | QA-only login (`DEV_AUTH_ENABLED=true`) |
| GET | `/me` | current user + organizer profile |
| PATCH | `/me` | display name / photo |
| POST | `/me/push-token` | register FCM device token |
| DELETE | `/me/push-token` | unregister token |
| GET | `/me/notifications` | notification inbox |
| POST | `/me/notifications/{id}/read` | mark read |

### Booking and tickets

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/events/{id}/bookings` | one-tap booking (simulated payment) |
| GET | `/me/bookings` | my bookings |
| DELETE | `/me/bookings/{id}` | cancel while event has not started |
| GET | `/me/tickets` | my tickets |
| GET | `/me/tickets/{id}/qr` | short-lived signed QR token |

### Organizer

| Method | Path | Purpose |
| --- | --- | --- |
| PUT | `/organizer/profile` | organization details |
| POST | `/organizer/events` | create draft |
| GET | `/organizer/events` | own events incl. drafts |
| PATCH | `/organizer/events/{id}` | edit draft/published event |
| POST | `/organizer/events/{id}/publish` | validate + publish |
| POST | `/organizer/events/{id}/cancel` | cancel, notify all attendees |
| GET | `/organizer/events/{id}/attendees` | attendee and ticket status |
| POST | `/organizer/events/{id}/handlers` | assign handler + gate ID |
| DELETE | `/organizer/events/{id}/handlers/{handler_id}` | remove assignment |

### Event-day gate

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/gate/events` | events/gates assigned to me |
| GET | `/gate/events/{id}/config` | event info + Ed25519 public key + TTL policy |
| POST | `/gate/events/{id}/check-in` | online check-in |
| POST | `/gate/events/{id}/scans/sync` | batch offline scans (≤ 200, idempotent) |
| GET | `/gate/events/{id}/stats` | checked-in / remaining counts |

### Admin / operations

| Method | Path | Purpose |
| --- | --- | --- |
| PATCH | `/admin/users/{id}/role` | assign `user`/`organizer`/`handler`/`admin` |
| POST | `/admin/sync/seoul` | trigger Seoul import |
| POST | `/admin/sync/weather` | trigger weather refresh |
| GET | `/admin/sync-runs` | ingestion audit |
| GET | `/admin/stats` | platform counters |

---

## 7. Security and abuse controls

- Every JWT is checked for signature, expiry, issuer, and active user on each request.
- Firebase ID tokens are verified against Google's JWKS with audience/issuer validation; JWKS cached 6 h.
- Role is loaded from the database, so revoking a role takes effect immediately.
- `DEV_AUTH_ENABLED=false` by default; dev login is compiled in but unreachable in production config.
- Secrets are env-only. The server refuses to start in `APP_ENV=production` with default secrets.
- QR token TTL 120 s (configurable, max 300 s), 60 s clock skew allowance.
  Tokens are bound to ticket + event; tampering or reuse for another event fails verification.
- QR endpoint only returns tokens for the authenticated owner with an active ticket.
- Offline batch size capped at 200; each item is idempotent; unknown/tampered tokens are recorded as
  `invalid` without leaking whether a ticket exists.
- SQL is parameterized; event updates are scoped by `organizer_id`.
- CORS is configurable (default `*` only for local development).
- Request IDs and structured logs support incident tracing.

---

## 8. Sprint plan

### Sprint 1 — 2026-11-03 → 2026-11-08 · Foundation (this repository)

- [x] Repository layout, Rust workspace, CI skeleton, Docker/Compose.
- [x] PostgreSQL schema + migrations + seed data.
- [x] axum app skeleton, config, error envelope, tracing, health/readiness.
- [x] Auth (Firebase exchange + dev login), JWT, RBAC extractors.
- [x] Event discovery API and organizer event CRUD.
- [x] Booking + ticket issuance.
- [x] Ed25519 QR issue/verify and gate check-in/sync API.
- [x] Background worker skeletons + integrations.
- [x] Tests and smoke script.
- [x] API contract for the Android team.

**Exit criteria:** `cargo test` green, smoke flow completes against a real PostgreSQL, Android team can
integrate against documented endpoints.

### Sprint 2 — 2026-11-09 → 2026-11-15 · Integrations

- [ ] Connect live Seoul Open Data Plaza key; validate field mappings on real payloads.
- [ ] Validate Open-Meteo risk thresholds with PM/QA on sample event days.
- [ ] Firebase project configuration end-to-end (Android Google login → backend JWT).
- [ ] Load test discovery + booking (target: 200 rps reads, p95 < 200 ms locally).
- [ ] Client feedback round on error codes and pagination.

### Sprint 3 — 2026-11-16 → 2026-11-22 · Feature completion

- [ ] Organizer dashboard aggregates and CSV export (if PM requests).
- [ ] FCM push with production service account; verify cancellation and weather alerts on devices.
- [ ] Gate offline flow on physical devices (airplane mode scan → online sync).
- [ ] QA test cases for RBAC negative paths and QR tamper/replay.
- [ ] Rate limiting / gateway policy review.

### Sprint 4 — 2026-11-23 → 2026-11-29 · Integration and hardening

- [ ] End-to-end tests with the Android client.
- [ ] Fix QA findings; add indexes based on slow-query log.
- [ ] Backup/restore and migration rehearsal.
- [ ] Deploy staging; configure monitoring/alerts (5xx, sync failures, notification backlog).

### Sprint 5 — 2026-11-30 → 2026-12-06 · Demo readiness

- [ ] Freeze API, seed demo events/bookings, warm cache.
- [ ] Demo runbook (organizer creates event → user books → handler scans offline → sync).
- [ ] Production deployment and on-call checklist.
- [ ] Final defect triage.

---

## 9. Testing and quality gates

| Layer | Coverage |
| --- | --- |
| Unit | QR sign/verify, tamper/expiry/wrong-event, date parsing, weather risk rules, password-free auth claims |
| Integration (`sqlx::test`) | dev login → create/publish event → book → QR → gate check-in → duplicate sync |
| Negative paths | duplicate booking, over-capacity, wrong role, tampered QR, cancelled event check-in |
| Smoke | `scripts/smoke.sh` against a running server + PostgreSQL |
| Static | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` |
| CI | GitHub Actions with PostgreSQL service; migrations on fresh DB |

**Definition of done:** migrations apply cleanly to an empty DB; all tests pass; smoke script passes;
README documents every env var; no secrets in the repository; API errors use one stable envelope.

---

## 10. Operations

### Environments

| Variable | Required | Default | Notes |
| --- | --- | --- | --- |
| `DATABASE_URL` | yes | local dev URL | PostgreSQL connection string |
| `BIND_ADDR` | no | `0.0.0.0:8080` | listen address |
| `APP_ENV` | no | `development` | `production` enforces strong secrets |
| `JWT_SECRET` | prod | dev secret | HS256 signing key, ≥ 32 bytes in prod |
| `JWT_TTL_HOURS` | no | `24` | session lifetime |
| `DEV_AUTH_ENABLED` | no | `true` in dev | must be `false` in production |
| `ADMIN_EMAILS` | no | — | comma-separated; auto-promote on login |
| `FIREBASE_PROJECT_ID` | for real auth | — | audience/issuer validation |
| `SEOUL_OPEN_API_KEY` | for ingestion | — | sync skipped when absent |
| `SEOUL_API_BASE` | no | `http://openapi.seoul.go.kr:8088` | |
| `OPEN_METEO_BASE` | no | `https://api.open-meteo.com` | |
| `TICKET_SIGNING_KEY` | prod | derived from JWT secret | base64url 32-byte Ed25519 seed |
| `QR_TTL_SECS` | no | `120` | capped at 300 |
| `RUN_WORKERS` | no | `true` | disable for tests |
| `SEOUL_SYNC_INTERVAL_SECS` | no | `21600` | 6 h |
| `WEATHER_REFRESH_INTERVAL_SECS` | no | `1800` | 30 min |
| `NOTIFICATION_INTERVAL_SECS` | no | `15` | outbox poll |
| `CORS_ORIGINS` | no | `*` | comma-separated origins |
| `FCM_PROJECT_ID` | optional | — | push |
| `FCM_CLIENT_EMAIL` | optional | — | service account |
| `FCM_PRIVATE_KEY` | optional | — | PEM with `\n` escapes |
| `LOG_FORMAT` | no | `pretty` | `json` in production |

### Deployment

- Multi-stage Docker build (distroless runtime), migrations run at startup.
- Managed PostgreSQL with `pg_stat_statements`; daily backups.
- Health probes: `/health` (liveness) and `/ready` (DB).
- Alert on 5xx rate, sync failures, and notification backlog > 500 for 10 min.

---

## 11. Risks and mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| Seoul API schema drift / XML vs JSON | Import stops | Dual JSON/XML parsing, tolerant date/payload parsing, sync-run audit, per-row skip with logs |
| Venue coordinates missing | No weather | Weather skipped; client geocodes with Naver; manual organizer events require coordinates |
| Congested venue network | Gate stalls | Ed25519 offline verification, batch idempotent sync, capped batch size |
| QR screenshot sharing | Ticket reuse | 120 s TTL, server-side ticket state, duplicate scan detection, optional handler identity in scans |
| Capacity race | Overselling | Event row lock inside transaction; DB partial unique indexes |
| FCM outage | Alerts not pushed | Persisted inbox + retryable outbox (`pending`/`failed`) |
| Real payment expectations | Scope creep | Explicit simulated payment status/reference; gateway excluded per proposal |
| Single-process workers during scale-out | Duplicate syncs | Advisory lock for sync workers (implemented) + DB-backed idempotent upserts |

---

## 12. Deliverables in this repository

```
docs/IMPLEMENTATION_PLAN.md   this plan
docs/API.md                   request/response contract + curl examples
migrations/                   PostgreSQL schema
src/                          axum application, services, workers
scripts/seed.sql              demo data (events, users)
scripts/smoke.sh              end-to-end API smoke test
tests/                        integration tests
Dockerfile, compose.yaml      deployment
.github/workflows/ci.yml      format, clippy, tests
```
