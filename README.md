# WesClass Backend

Backend API for **WesClass**, the Seoul event discovery + booking + offline gate management app from
the Mobile Programming project proposal (WesClass Group, 2026).

Rust · axum · PostgreSQL · sqlx · Ed25519 QR tickets · Firebase auth · Seoul Open Data Plaza ·
Open-Meteo · optional Firebase Cloud Messaging.

- Implementation plan: [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md)
- Android/API contract: [`docs/API.md`](docs/API.md)
- End-to-end smoke test: [`scripts/smoke.sh`](scripts/smoke.sh)

---

## What is implemented

| Area | Backend behavior |
| --- | --- |
| Discovery | Filter/sort/paginate published Seoul events; capacity + weather risk included |
| Ingestion | Seoul Open Data Plaza `culturalEventInfo` sync (JSON with XML fallback) every 6 h |
| Weather | Open-Meteo hourly forecast for events in the next 72 h; risk classification + high-risk alerts |
| Auth | Firebase ID-token verification (Google JWKS) → local HS256 JWT; dev login for QA |
| RBAC | `user`, `organizer`, `handler`, `admin`; roles re-read from PostgreSQL per request |
| Booking | One-tap booking, capacity lock, simulated payment, cancellation, attendee tracking |
| Tickets | Ed25519-signed short-lived QR tokens; public key delivered to gate devices |
| Gate | Online check-in, offline batch sync (max 200), duplicate/replay detection, stats |
| Notifications | Persistent inbox + FCM HTTP v1 outbox (cancellation, updates, weather alerts) |
| Ops | Migrations on startup, health/readiness, structured tracing, request IDs, sync audit log |

Real payment gateways, iOS, and web clients are intentionally out of scope per the proposal.

---

## Quickstart

### Option A — Docker Compose

```bash
cp .env.example .env             # optional; compose has development defaults
docker compose up --build -d

# Demo data (run after the API has applied migrations)
docker compose exec -T db psql -U postgres -d wesclass -f /scripts/seed.sql

curl http://localhost:8080/ready
curl http://localhost:8080/api/v1/events
```

### Option B — local Rust + PostgreSQL

Requirements: Rust 1.88+ (2024 edition), PostgreSQL 16+.

```bash
cp .env.example .env
createdb wesclass
createdb wesclass_test          # used by integration tests

cargo run                       # applies migrations automatically
```

In another terminal:

```bash
psql "$DATABASE_URL" -f scripts/seed.sql
./scripts/smoke.sh
```

The API listens on `http://localhost:8080` by default.

### Demo accounts (dev login)

`DEV_AUTH_ENABLED=true` lets QA/demo clients log in without Google:

```bash
curl -X POST http://localhost:8080/api/v1/auth/dev \
  -H 'content-type: application/json' \
  -d '{"email":"organizer@wesclass.dev","display_name":"Demo Organizer","role":"organizer"}'
```

Seed accounts: `organizer@wesclass.dev`, `user@wesclass.dev`, `handler@wesclass.dev`,
`admin@wesclass.dev`. `admin` requires the email in `ADMIN_EMAILS` when using dev login.

### Smoke test

```bash
# API must be running; dev auth must be enabled
./scripts/smoke.sh
```

It creates three fresh dev accounts, publishes an event, books a ticket, downloads the gate public key,
checks in, replays the scan idempotently, cancels the event, and verifies the notification inbox.

---

## Configuration

Copy `.env.example` to `.env`. All variables are read from the environment.

| Variable | Required | Default | Purpose |
| --- | --- | --- | --- |
| `DATABASE_URL` | yes | local Postgres URL | PostgreSQL connection string |
| `BIND_ADDR` | no | `0.0.0.0:8080` | Listen address |
| `APP_ENV` | no | `development` | `production` enforces strong secrets |
| `JWT_SECRET` | production | dev secret | HS256 session key, ≥ 32 chars |
| `JWT_TTL_HOURS` | no | `24` | Session lifetime |
| `DEV_AUTH_ENABLED` | no | `true` in dev | QA login; must be false in production |
| `ADMIN_EMAILS` | no | — | Comma-separated; auto-admin on login |
| `FIREBASE_PROJECT_ID` | for Google auth | — | Firebase audience/issuer validation |
| `SEOUL_OPEN_API_KEY` | for ingestion | — | Seoul Open Data Plaza key; sync disabled if empty |
| `SEOUL_API_BASE` | no | `http://openapi.seoul.go.kr:8088` | |
| `OPEN_METEO_BASE` | no | `https://api.open-meteo.com` | |
| `TICKET_SIGNING_KEY` | production | derived from JWT secret | Ed25519 seed: hex, base64, or base64url (32 bytes) |
| `QR_TTL_SECS` | no | `120` | Clamped to 30–300 |
| `RUN_WORKERS` | no | `true` | Disable background workers in tests/jobs |
| `SEOUL_SYNC_INTERVAL_SECS` | no | `21600` | 6 h |
| `WEATHER_REFRESH_INTERVAL_SECS` | no | `1800` | 30 min |
| `NOTIFICATION_INTERVAL_SECS` | no | `15` | Outbox poll |
| `CORS_ORIGINS` | no | `*` | Comma-separated origins |
| `FCM_PROJECT_ID` | optional | — | Push notifications |
| `FCM_CLIENT_EMAIL` | optional | — | Service-account email |
| `FCM_PRIVATE_KEY` | optional | — | Service-account PEM (literal `\n` accepted) |
| `LOG_FORMAT` | no | `pretty` | `json` for production log collectors |

`APP_ENV=production` refuses the default JWT secret and `DEV_AUTH_ENABLED=true`.

### Generating a ticket signing key

```bash
openssl rand -hex 32
# put the 64-char hex value in TICKET_SIGNING_KEY
```

The public half is served by `GET /api/v1/gate/events/{id}/config`; only the seed stays on the server.
Rotating the key invalidates already-issued QR tokens (they are short-lived, so this is safe).

---

## Database

Migrations live in `migrations/` and are embedded into the binary; they run automatically on startup.
Tables: `users`, `organizer_profiles`, `events`, `bookings`, `tickets`, `scans`, `gate_assignments`,
`weather_snapshots`, `notifications`, `push_tokens`, `sync_runs`.

Integrity is enforced in PostgreSQL where it matters:

- partial unique index for one active booking per user/event;
- `UNIQUE booking_id` on tickets;
- `UNIQUE client_scan_id` on scans (offline retry safety);
- unique `(external_source, external_id)` for imported events;
- check constraints for prices, event time order, coordinates, and payment state.

Seed demo data:

```bash
psql "$DATABASE_URL" -f scripts/seed.sql
```

The seed is idempotent and creates three published Seoul events, one weather snapshot, and demo users.

---

## Tests

```bash
# Unit tests only
cargo test --lib

# Full suite (integration tests need PostgreSQL)
createdb wesclass_test
DATABASE_URL=postgres://postgres:postgres@localhost:5432/wesclass_test cargo test

cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

Integration tests use `#[sqlx::test]`, which creates an isolated database per test and applies
`migrations/`. Covered scenarios:

- full organizer → visitor → handler booking/check-in/sync/cancellation flow;
- duplicate booking and capacity enforcement;
- tampered QR recording;
- role guards for visitors and unassigned handlers;
- Firebase configuration error path and dev-admin allowlist.

CI (`.github/workflows/ci.yml`) runs fmt, clippy, and the full test suite against PostgreSQL 18.

---

## Project layout

```
src/
  main.rs                 binary entrypoint, tracing, startup, graceful shutdown
  lib.rs                  router composition, CORS, request IDs
  config.rs               env configuration + production guards
  state.rs                shared app state (DB, JWT, signer, Firebase, FCM)
  error.rs                uniform error envelope
  extract.rs              envelope-preserving JSON/query/path extractors
  models.rs               database rows, enums, response shapes
  auth/                   JWT, Firebase JWKS verifier, RBAC extractor
  routes/                 auth, events, bookings, me, organizer, gate, admin, health
  services/               Seoul sync, weather, tickets (Ed25519), notifications, FCM
  workers.rs              background sync/weather/notification loops
migrations/               PostgreSQL schema
scripts/                  seed.sql, smoke.sh
tests/                    sqlx integration tests
docs/                     implementation plan + API contract
```

---

## Operational notes

- **Migrations** are applied at startup; deploy one API replica first or run with `RUN_WORKERS=false`
  for a migration-only job if your platform requires it.
- **Workers** are safe to run in multiple replicas: Seoul sync uses a PostgreSQL advisory lock,
  weather alerts are deduplicated for 12 h, and the notification outbox uses
  `FOR UPDATE SKIP LOCKED`.
- **Seoul sync** is skipped without `SEOUL_OPEN_API_KEY`; seed data still works for demos.
- **FCM** is optional. Without credentials, notifications are stored in the inbox and marked `skipped`
  for push; the app still sees them via `/me/notifications`.
- **Health probes**: `/health` for liveness, `/ready` for DB readiness.
- **Backups**: use managed PostgreSQL daily backups + PITR; run a restore rehearsal before the demo.

### Production checklist

1. Set `APP_ENV=production`, strong `JWT_SECRET`, `DEV_AUTH_ENABLED=false`.
2. Set `TICKET_SIGNING_KEY` (hex/base64, 32 bytes).
3. Set `FIREBASE_PROJECT_ID` and test Google login on a physical Android device.
4. Set `SEOUL_OPEN_API_KEY` and verify one manual sync via `/admin/sync/seoul`.
5. Configure FCM service-account credentials and test cancellation/weather pushes.
6. Set `CORS_ORIGINS` to the actual origins (or leave `*` only for local).
7. Configure `LOG_FORMAT=json`, 5xx/sync/notification alerts, and PostgreSQL backups.
