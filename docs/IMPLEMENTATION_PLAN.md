# SeoRoute Backend — Implementation Plan

**Project:** SeoRoute / WesClass — Seoul event discovery, booking, and offline-capable gate management
**Role:** Backend Engineer (Miko)
**Plan date:** 2026-11-28
**Database source of truth:** [`WesClass/SeoRouteDB`](https://github.com/WesClass/SeoRouteDB) (DB Engineer: Riodino)

---

## 1. Product context

SeoRoute unifies three flows for visitors in Seoul:

1. **Discovery** — official events ingested from Seoul Open Data Plaza `culturalEventInfo`, enriched
   with Open-Meteo rain risk.
2. **Booking / interest** — `free_open` events use an “Interested” button; `free_booking` and `paid`
   events issue tickets (paid uses simulated payment only).
3. **Gate management** — ticketing staff scan a rotating HMAC QR code. Scanning must keep working
   offline and sync later under congested venue networks.

Roles from SeoRouteDB: `attendee`, `organizer`, `ticketing`, `admin`. Organizer and ticketing accounts
belong to an `organizers` row.

---

## 2. Backend scope

### In scope

- REST API for the Android client (Kotlin + Jetpack Compose).
- Firebase ID-token verification and local JWT session.
- SeoRouteDB schema, migrations, seed, database-rule tests.
- Seoul Open Data Plaza ingestion worker (idempotent `(source, external_id)` upsert).
- Open-Meteo weather worker for outdoor events in the next 48 h.
- Interest, booking, simulated payment, cancellation/refund.
- Dynamic HMAC-SHA256 QR tickets and offline ticket manifest.
- Idempotent offline scan sync with earliest-scan-wins conflict resolution.
- Organizer event management, attendee tracking, ticketing-staff management.
- Notification inbox with best-effort FCM push.
- Dev login for QA/demo when explicitly enabled.
- Seed data, smoke test, Docker/CI, API contract.

### Out of scope (per proposal)

- Real payment gateway integration.
- iOS/web clients.
- Naver Map rendering (client SDK; backend stores coordinates).
- FCM delivery outbox (schema has an inbox but no push-delivery table; push is best effort).

---

## 3. Architecture

```
Android app (Kotlin/Compose)
        │ HTTPS / JSON, Bearer JWT
        ▼
┌─────────────────────────────────────────────────────────────┐
│  seoroute-backend (Rust, axum + tokio)                      │
│                                                             │
│  HTTP routes ── auth extractors (RBAC) ── handlers          │
│       │                                                     │
│  Services: bookings · HMAC tickets · notifications · FCM    │
│            Seoul sync · Open-Meteo                          │
│       │                                                     │
│  sqlx (runtime queries, parameterized)                      │
└───────┬───────────────────────────────┬─────────────────────┘
        │                               │
  PostgreSQL (SeoRouteDB)         External APIs
  organizers/users/events         · Seoul Open Data Plaza
  tickets/payments/scans          · Open-Meteo
  interests/notifications         · Google securetoken JWKS
                                  · Firebase Cloud Messaging
```

Background workers run inside the API process and are safe to run in one or more replicas:

| Worker | Cadence | Behavior |
| --- | --- | --- |
| Seoul sync | every 6 h, first after 15 s | advisory lock, paginated fetch, UPSERT, `sync_runs` audit |
| Weather refresh | every 30 min | outdoor events in next 48 h, stale after 3 h, max 50/run |
| FCM push | on event | best-effort after notification rows commit |

`RUN_WORKERS=false` disables both loops for tests/migrations-only jobs.

---

## 4. Database (SeoRouteDB)

The team schema is vendored verbatim as `migrations/20261124000001_init_schema.sql`. Key rules enforced
by PostgreSQL:

- roles: `attendee | organizer | ticketing | admin`; organizer/ticketing require `organizer_id`, the
  other roles require it to be null;
- `free_open` has null capacity/remaining and price 0;
- `free_booking` has capacity > 0, price 0; `paid` has capacity > 0, price > 0;
- `remaining_capacity BETWEEN 0 AND capacity` (anti-overbooking);
- one active ticket per user/event (`uq_tickets_active_per_user_event`);
- `ticket_secret` unique; attended tickets require `scanned_at`; cancelled tickets require
  `cancelled_at`;
- Seoul events unique on `(source, external_id)`, so sync is idempotent;
- scans unique on `client_scan_id` (UUID) for offline retry safety.

ERD: `organizers → users/events`, `users/events → event_interests`, `users/events → tickets`,
`tickets → payments`, `tickets/events → ticket_scans`, `users → device_tokens/notifications`.

Only additive backend table: `sync_runs` (`migrations/20261128000001_ops.sql`) for ingestion health.

---

## 5. API surface

Base path `/api/v1`. Full contract in [`docs/API.md`](API.md).

| Area | Endpoints |
| --- | --- |
| Auth | `POST /auth/sync`, `/auth/firebase`, `/auth/dev` |
| Me | `GET/PATCH /me`, `/me/dashboard`, `/me/tickets`, `/me/tickets/{id}/qr`, `/me/interests`, `/me/notifications`, `/me/device-tokens` |
| Discovery | `GET /events`, `/events/{id}`, `/events/{id}/weather`, `/meta/filters` |
| Interest | `POST/DELETE /events/{id}/interest` |
| Booking | `POST /events/{id}/book`, `DELETE /tickets/{id}` |
| Organizer | `GET/PUT /organizer/profile`, CRUD `/organizer/events`, cancel, attendees, `/organizer/staff` |
| Ticketing | `GET /ticketing/events`, manifest `/tickets`, `/stats`, `/check-in`, `/scans` |
| Admin | role assignment, users/organizers, sync triggers, sync runs, stats |
| Health | `/health`, `/ready` |

### Dynamic QR

`ticket_secret` is a random 32-byte hex value. The QR is:

```
counter = floor(unix_time / QR_PERIOD_SECS)   // 15 s
token   = ticket_id + ":" + hex(HMAC-SHA256(ticket_secret, counter))
```

The attendee app regenerates it; the gate accepts ±1 window. The server re-verifies at sync time,
distinguishes `expired` from `invalid`, and applies earliest-scan-wins. The manifest endpoint exposes
secrets only to ticketing/organizer staff of that organizer and admins.

---

## 6. Security

- JWT HS256, issuer-checked, role re-read from DB on each request.
- Firebase ID tokens verified against Google JWKS with audience/issuer checks; cache 6 h.
- `DEV_AUTH_ENABLED=false` in production; admin dev login restricted to `ADMIN_EMAILS`.
- Organizer endpoints scope by `organizer_id`; admins bypass for support.
- Ticketing access is organizer-scoped; no global gate assignment table.
- SQL is parameterized; dynamic filters use `QueryBuilder`.
- Simulated payment only; amounts/rules enforced by PostgreSQL.
- Ticket secrets are bearer credentials: owner-only QR endpoint, staff-only manifest endpoint,
  encrypted storage on Android, never logged.
- CORS configurable; production refuses default secrets.

---

## 7. Sprint plan

### Sprint 1 — 2026-11-03 → 11-08 · Foundation

- [x] Repository, Rust/axum skeleton, config, error envelope, health.
- [x] Auth (Firebase + dev), JWT, RBAC.
- [x] Initial event/booking/QR implementation.
- [x] CI/Docker skeleton.

### Sprint 2 — 2026-11-09 → 11-15 · Integrations

- [x] Firebase login exchange.
- [x] Seoul Open Data JSON/XML parser + idempotent sync.
- [x] Open-Meteo weather + alerts.
- [ ] Validate field mapping against a live Seoul API key.
- [ ] Firebase project end-to-end on a physical device.

### Sprint 3 — 2026-11-16 → 11-22 · Feature completion

- [x] Organizer event CRUD, cancel broadcasts, attendees.
- [x] Free-open interests.
- [x] Simulated payments + refunds.
- [x] Offline manifest and scan sync.
- [ ] FCM with production service account on devices.

### Sprint 4 — 2026-11-23 → 11-29 · SeoRouteDB alignment & hardening

- [x] Replace backend schema with SeoRouteDB migration and seed.
- [x] Adapt roles (`attendee/organizer/ticketing/admin`), organizers, access types.
- [x] Replace Ed25519 QR with `ticket_secret` HMAC dynamic QR per DB design.
- [x] Adapt weather inline fields and interests.
- [x] Rewrite integration tests and smoke flow.
- [x] Run SeoRouteDB's 19 database rule tests (`scripts/db_rules_test.sql`).
- [ ] Android end-to-end integration on device.
- [ ] Staging deployment and monitoring.

### Sprint 5 — 2026-11-30 → 12-06 · Demo readiness

- [ ] Freeze API and seed demo events.
- [ ] Demo runbook: organizer creates → attendee books → ticketing scans offline → sync → cancel.
- [ ] Production deployment and on-call checklist.
- [ ] Final QA triage.

---

## 8. Testing

| Layer | Coverage |
| --- | --- |
| Unit | HMAC QR generation/verify/skew/expiry/tamper, Seoul date/JSON/XML parsing, weather risk, JWT |
| Integration (`sqlx::test`) | full booking → manifest → check-in → sync → cancel → notifications; free_open interest; paid/refund; quota; duplicate; role guards; staff assignment |
| Database rules | SeoRouteDB's 19 constraints/query tests, run after migrations+seed |
| Smoke | `scripts/smoke.sh` against a live server + PostgreSQL |
| Static | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` |

---

## 9. Operations

- Migrations run at startup; SeoRouteDB migration is vendored.
- `sync_runs` audit exposed via `/admin/sync-runs`.
- Workers use DB advisory locks/deduplication; FCM push is best-effort and the inbox is authoritative.
- Health probes `/health` and `/ready`.
- Production checklist: strong secrets, `DEV_AUTH_ENABLED=false`, Firebase project, Seoul key, FCM
  service account, CORS origins, JSON logs, backups, DB timezone `Asia/Seoul` or UTC.

---

## 10. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Seoul API schema drift / XML vs JSON | Dual parser, tolerant date parsing, sync-run audit, row-level skip |
| Missing coordinates | Weather skipped; client can use Naver Map; manual organizer events supply coordinates |
| Venue network congestion | Offline manifest + HMAC local validation + idempotent batch sync |
| QR screenshot sharing | 15 s rotation, ±1 window, server early-scan-wins, duplicate detection |
| Capacity race | atomic `UPDATE … WHERE remaining_capacity > 0` in a transaction |
| FCM outage | Notifications persisted in inbox; push is best effort |
| Secrets on scanner devices | Organizer-scoped manifest, encrypted Room DB, short-lived dynamic QR |
| Seed placeholders vs real Firebase UIDs | Firebase login adopts UID by matching email on first login |
