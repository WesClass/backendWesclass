# SeoRoute Backend

Backend API for **SeoRoute / WesClass**, the Seoul event discovery + booking + offline gate management
app from the Mobile Programming project proposal (WesClass Group, 2026).

Rust · axum · PostgreSQL · sqlx · Firebase auth · HMAC dynamic QR tickets · Seoul Open Data Plaza ·
Open-Meteo · optional Firebase Cloud Messaging.

The product database is the team's **SeoRouteDB** schema (`migrations/20261124000001_init_schema.sql`,
from `WesClass/SeoRouteDB`). This backend follows that schema and its reference queries. The only
additive migration is `20261128000001_ops.sql`, an internal `sync_runs` audit table.

- Implementation plan: [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md)
- Android/API contract: [`docs/API.md`](docs/API.md)
- Firebase setup: [`docs/FIREBASE_SETUP.md`](docs/FIREBASE_SETUP.md)
- End-to-end smoke test: [`scripts/smoke.sh`](scripts/smoke.sh)
- Database rule tests: [`scripts/db_rules_test.sql`](scripts/db_rules_test.sql)

---

## What is implemented

| Area | Backend behavior |
| --- | --- |
| Identity | Firebase ID-token verification → local JWT; roles `attendee`, `organizer`, `ticketing`, `admin` |
| Discovery | Filter/sort/paginate published Seoul events by access type, category, district, outdoor flag, date |
| Interests | `free_open` events use an “Interested” button; any published event can be saved (heart); no ticket/quota |
| Booking | `free_booking` / `paid` tickets with atomic quota decrement; simulated payments; cancel + refund |
| Dynamic QR | `ticket_secret` + HMAC-SHA256 counter that rotates every 15 seconds |
| Offline gate | Ticketing staff download the event's ticket secrets, validate QR offline, sync scans idempotently |
| Organizers | Event CRUD, publish/cancel, attendee tracking, ticketing-staff management |
| Ingestion | Seoul Open Data Plaza `culturalEventInfo` sync (JSON with XML fallback) every 6 h |
| Weather | Open-Meteo refresh for outdoor events in the next 48 h; `rain_risk`, probability, mm; alerts |
| Notifications | Persistent inbox + best-effort FCM push (booking, cancellation, updates, weather) |
| Ops | Migrations on startup, health/readiness, structured logs, request IDs, sync audit endpoint |

Real payment gateways are intentionally simulated (project scope). iOS/web clients are out of scope.

---

## Quickstart

### Option A — Docker Compose

```bash
cp .env.example .env             # optional; compose has development defaults
docker compose up --build -d

# Demo data (run after the API has applied migrations)
docker compose exec -T db psql -U postgres -d seoroute -f /scripts/seed.sql

curl http://localhost:8080/ready
curl http://localhost:8080/api/v1/events
```

### Option B — local Rust + PostgreSQL

Requirements: Rust 1.88+ (2024 edition), PostgreSQL 16+.

```bash
cp .env.example .env
set -a; source .env; set +a      # export DATABASE_URL etc. into this shell
createdb seoroute
createdb seoroute_test          # used by integration tests

cargo run                       # applies migrations automatically
```

In another terminal:

```bash
psql "$DATABASE_URL" -f scripts/seed.sql
./scripts/smoke.sh
```

The API listens on `http://localhost:8080` by default.

### Demo accounts

The seed (from SeoRouteDB) creates one account per role. Use dev login while Firebase is not configured:

| Email | Role | Organizer |
| --- | --- | --- |
| `admin@seoroute.example` | admin | — |
| `organizer@hanganglive.example` | organizer | Hangang Live Productions |
| `gate1@hanganglive.example` | ticketing | Hangang Live Productions |
| `attendee1@example.com` | attendee | — |
| `attendee2@example.com` | attendee | — |

```bash
curl -X POST http://localhost:8080/api/v1/auth/dev \
  -H 'content-type: application/json' \
  -d '{"email":"organizer@hanganglive.example","name":"Hangang Live EO","role":"organizer"}'
```

- `admin@seoroute.example` must be listed in `ADMIN_EMAILS` (already the default in `.env.example`).
- Firebase Email/Password accounts exist for all five demo emails. The shared test password is stored in
  `secrets/test-accounts.txt` (gitignored). Sign in with Firebase, then exchange the ID token at
  `/api/v1/auth/sync`; the seeded role and organizer are preserved.
- Recreate everything with:
  ```bash
  ./scripts/seed_test_accounts.sh --reset
  ```
  The script seeds PostgreSQL, creates/updates the Firebase Email/Password users, verifies each role
  through the running backend, and rewrites `secrets/test-accounts.txt`. Omit `--reset` to keep existing
  demo data, or pass `--no-firebase` for database-only seeding. If `psql` is unavailable, start the
  compose `db` service or set `PSQL_CONTAINER=<postgres-container>`.
- For a new organizer/ticketing email, dev login creates a shared **WesClass Dev Organizer**.
- Seeded rows have placeholder Firebase UIDs starting with `dev-`; dev login matches by email. A real
  Firebase login with a verified email adopts the placeholder UID on first sign-in. Accounts already
  linked to another Firebase UID return `409`.

### Smoke test

```bash
# API must be running; dev auth enabled
./scripts/smoke.sh
```

It creates fresh dev accounts, publishes a `free_booking` event, books a ticket, downloads the offline
ticket manifest, generates a dynamic HMAC QR token, checks in, replays the scan idempotently, cancels the
event, and verifies the notification inbox.

---

## Configuration

Copy `.env.example` to `.env`. All variables are read from the environment.

| Variable | Required | Default | Purpose |
| --- | --- | --- | --- |
| `DATABASE_URL` | yes | local `seoroute` URL | PostgreSQL connection string |
| `BIND_ADDR` | no | `0.0.0.0:8080` | Listen address |
| `APP_ENV` | no | `development` | `production` enforces strong secrets |
| `JWT_SECRET` | production | dev secret | HS256 session key, ≥ 32 chars |
| `JWT_TTL_HOURS` | no | `24` | Session lifetime |
| `DEV_AUTH_ENABLED` | no | `false` | QA login; `.env.example` enables it locally; must be false in production |
| `ADMIN_EMAILS` | no | — | Comma-separated; auto-admin on Firebase login / allowed for dev admin |
| `FIREBASE_PROJECT_ID` | for Google auth | — | Firebase audience/issuer validation; falls back to the FCM service-account project |
| `QR_PERIOD_SECS` | no | `15` | Dynamic QR rotation period (app must match) |
| `SEOUL_OPEN_API_KEY` | for ingestion | — | Seoul Open Data Plaza key for the `culturalEventInfo` dataset (`OA-23041`); sync disabled if empty |
| `SEOUL_API_BASE` | no | `http://openapi.seoul.go.kr:8088` | |
| `OPEN_METEO_BASE` | no | `https://api.open-meteo.com` | |
| `RUN_WORKERS` | no | `true` | Disable background workers in tests/jobs |
| `SEOUL_SYNC_INTERVAL_SECS` | no | `21600` | 6 h |
| `WEATHER_REFRESH_INTERVAL_SECS` | no | `1800` | 30 min |
| `CORS_ORIGINS` | no | `*` | Comma-separated origins |
| `FCM_SERVICE_ACCOUNT_PATH` | optional | — | Path to the Firebase service-account JSON (recommended) |
| `FCM_SERVICE_ACCOUNT_JSON` | optional | — | Raw service-account JSON (alternative) |
| `FCM_PROJECT_ID` | optional | — | Legacy FCM project ID |
| `FCM_CLIENT_EMAIL` | optional | — | Legacy service-account email |
| `FCM_PRIVATE_KEY` | optional | — | Legacy service-account PEM (literal `\n` accepted) |
| `LOG_FORMAT` | no | `pretty` | `json` for production log collectors |

`APP_ENV=production` refuses the default JWT secret and `DEV_AUTH_ENABLED=true`.

### Seoul Open Data

The project uses the **서울시 문화행사 정보** dataset (`OA-23041`) through the
`culturalEventInfo` endpoint:

```
http://openapi.seoul.go.kr:8088/{SEOUL_OPEN_API_KEY}/json/culturalEventInfo/{start}/{end}/
```

The key is free from <https://data.seoul.go.kr/> (Open API → 인증키 신청). Put it in `.env` as
`SEOUL_OPEN_API_KEY`; `.env` is gitignored. A full sync imports all pages and keeps only events that
have not ended more than 30 days ago. The importer uses the `cultcode` query parameter in
`HMPG_ADDR` as `external_id` when available, falling back to a hash of title/date/place/organizer.

---

## Firebase

See [`docs/FIREBASE_SETUP.md`](docs/FIREBASE_SETUP.md) for the full walkthrough. The current Firebase
project is **`mobdevfinpro`** (Android package `com.example.seoroute`); the generated
`google-services.json` is at `firebase/google-services.json`.

The short version:

- Firebase login (Google or email/password) needs only `FIREBASE_PROJECT_ID`. Both providers are enabled in the demo project; Firebase handles passwords, and the backend requires a verified email.
- Push notifications need a Firebase service-account JSON:
  ```env
  FCM_SERVICE_ACCOUNT_PATH=./secrets/firebase-service-account.json
  ```
  `secrets/` is gitignored.
- Check `/ready`: `firebase_auth_configured` and `fcm_configured` should both be `true` when set up.

---

## Dynamic QR and offline gate flow

1. Attendee books a `free_booking`/`paid` event. The backend creates a ticket with a random 32-byte
   `ticket_secret`.
2. `GET /api/v1/me/tickets/{id}/qr` returns the secret and a current token:
   `ticket_id:hmac_sha256(secret, floor(unix_time / 15))`. The HMAC key is the 64-character hex
   `ticket_secret` string exactly as returned (not the decoded bytes).
3. The Android app stores the secret and regenerates the QR every 15 seconds.
4. Ticketing staff call `GET /api/v1/ticketing/events/{id}/tickets` while online to cache
   `(ticket_id, ticket_secret, status, scanned_at)` in the scanner's local Room DB.
5. Offline, the scanner verifies the HMAC and expiry locally.
6. On reconnect, `POST /api/v1/ticketing/events/{id}/scans` sends a batch (max 200). `client_scan_id`
   is a UUID and makes retries idempotent. The server verifies the HMAC against `scanned_at`, applies the
   earliest-scan-wins rule, and records `accepted`, `duplicate`, `already_used`, `invalid`, or `expired`.

The public QR endpoint is owner-only. The manifest endpoint is limited to ticketing/organizer staff of
the event's organizer, plus admins.

---

## Database

The schema is the team's SeoRouteDB schema; see `migrations/20261124000001_init_schema.sql`. If you
used the earlier backend prototype, create a fresh `seoroute` database (or drop the old `wesclass`
database) because the previous migration set is no longer shipped. Key tables:

`organizers`, `users`, `events`, `event_interests`, `tickets`, `payments`, `ticket_scans`,
`device_tokens`, `notifications`, plus the backend's `sync_runs` audit table.

Integrity is enforced in PostgreSQL:

- one active ticket per user/event (`uq_tickets_active_per_user_event`);
- `free_open` has no capacity/price; `free_booking`/`paid` require positive capacity;
- `remaining_capacity` cannot go below 0 or above `capacity`;
- `paid` requires `price > 0`; `free_booking` requires `price = 0`;
- Seoul API events are unique on `(source, external_id)`;
- attended tickets require `scanned_at`; cancelled tickets require `cancelled_at`;
- roles are constrained to `attendee | organizer | ticketing | admin`, with organizer/ticketing staff
  required to belong to an organizer.

Seed demo data (resets all product tables):

```bash
psql "$DATABASE_URL" -f scripts/seed.sql
```

Run the database engineer's rule tests after seeding:

```bash
make db-rules-test
# expects: === ALL TESTS PASSED (changes rolled back) ===
```

---

## Tests

```bash
# Unit tests only
cargo test --lib

# Full suite (integration tests need PostgreSQL)
createdb seoroute_test
DATABASE_URL=postgres://postgres:postgres@localhost:5432/seoroute_test cargo test

cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

Integration tests use `#[sqlx::test]`, which creates an isolated database per test and applies
`migrations/`. Covered scenarios:

- organizer → attendee → ticketing booking/check-in/sync/cancellation flow;
- free_open interest vs booking rejection;
- paid booking + payment + refund on cancellation;
- quota and duplicate-booking enforcement;
- tampered QR recording;
- role guards and organizer-staff assignment;
- Firebase configuration error path and dev-admin allowlist.

CI runs fmt, clippy, Rust tests, and the SeoRouteDB SQL rule tests against PostgreSQL 18.

---

## Project layout

```
src/
  main.rs                 binary entrypoint, tracing, startup, graceful shutdown
  lib.rs                  router composition, CORS, request IDs
  config.rs               env configuration + production guards
  state.rs                shared app state (DB, JWT, Firebase, FCM)
  error.rs                uniform error envelope
  extract.rs              envelope-preserving JSON/query/path extractors
  models.rs               database rows, enums, response shapes
  auth/                   JWT, Firebase JWKS verifier, RBAC extractor
  routes/                 auth, events, bookings, me, organizer, ticketing, admin, health
  services/               Seoul sync, weather, HMAC tickets, notifications, FCM
  workers.rs              background Seoul/weather loops
migrations/               SeoRouteDB schema + backend ops audit table
scripts/                  seed.sql, db rule tests, smoke.sh
tests/                    sqlx integration tests
docs/                     implementation plan + API contract
```

---

## Operational notes

- **Migrations** are applied at startup. The SeoRouteDB migration is vendored verbatim; only
  `sync_runs` is added for ingestion health.
- **Workers** are safe to run in multiple replicas: Seoul sync uses a PostgreSQL advisory lock, weather
  alerts are deduplicated for 12 h, and notifications are persisted in the inbox.
- **FCM push is best-effort**: the schema has no delivery outbox, so push failures are logged and the
  in-app notification remains available. Booking/cancellation/weather rows are never lost.
- **Seoul sync** is skipped without `SEOUL_OPEN_API_KEY`; seed data still works for demos.
- **Weather** only refreshes outdoor events in the next 48 h and writes inline event columns, matching
  SeoRouteDB.
- **Health probes**: `/health` for liveness, `/ready` for DB readiness.
- **Backups**: daily managed PostgreSQL backups + PITR; rehearse a restore before the demo.

### Production checklist

1. Set `APP_ENV=production`, strong `JWT_SECRET`, `DEV_AUTH_ENABLED=false`.
2. Set `FIREBASE_PROJECT_ID` / `FCM_SERVICE_ACCOUNT_PATH` and test Google login + push on a physical
   Android device.
3. Set `SEOUL_OPEN_API_KEY`; verify `/admin/sync/seoul` and `/admin/sync-runs`.
4. Register the FCM service-account credentials and test cancellation/weather pushes.
5. Set `CORS_ORIGINS` to the actual origins (or leave `*` only for local).
6. Configure `LOG_FORMAT=json`, 5xx/sync alerts, and PostgreSQL backups.
7. Confirm the DB timezone is `Asia/Seoul` (or UTC) so seed/demo times display as intended.
