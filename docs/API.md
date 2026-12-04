# SeoRoute Backend API Contract

Base URL (local): `http://localhost:8080`
Versioned prefix: `/api/v1`

All bodies are JSON. Timestamps are RFC 3339 UTC; the client should display them in
`Asia/Seoul` (UTC+9, no daylight saving). The database schema is SeoRouteDB; API field names follow it
(`start_time`, `end_time`, `access_type`, `ticket_secret`, etc.).

---

## Authentication

### Firebase login (Google or email/password)

```http
POST /api/v1/auth/sync
Content-Type: application/json

{ "id_token": "<firebase-id-token>" }
```

`/api/v1/auth/firebase` is an alias. The backend verifies the token against Google's JWKS, requires a
verified email, and upserts the user by `firebase_uid`. The endpoint is provider-agnostic: Google and
Email/Password Firebase tokens both work. Password sign-in is handled by the Firebase SDK on the
client; the backend never receives or stores the password. Unverified email/password accounts are
rejected with `401` until the address is verified. A seeded demo row whose placeholder UID starts
with `dev-` is adopted on first real login; an account already linked to a real Firebase UID returns
`409` rather than being taken over by email match.

### Dev login (QA only, `DEV_AUTH_ENABLED=true`; disabled by default)

```http
POST /api/v1/auth/dev
Content-Type: application/json

{
  "email": "organizer@hanganglive.example",
  "name": "Hangang Live EO",
  "role": "organizer",
  "organizer_id": null
}
```

- `role`: `attendee`, `organizer`, `ticketing`, `admin`.
- `organizer` / `ticketing` require an organizer. If `organizer_id` is omitted, the backend keeps the
  user's existing organizer or creates the shared **WesClass Dev Organizer**.
- `admin` is only allowed for emails in `ADMIN_EMAILS`.
- `display_name` is accepted as an alias for `name`.

### Session response

```json
{
  "access_token": "<jwt>",
  "token_type": "Bearer",
  "expires_in": 86400,
  "user": {
    "id": "...",
    "email": "organizer@hanganglive.example",
    "name": "Hangang Live EO",
    "photo_url": null,
    "role": "organizer",
    "organizer_id": "00000000-0000-0000-0000-000000000002",
    "is_active": true,
    "last_login_at": "2026-11-28T06:00:00Z",
    "created_at": "...",
    "updated_at": "..."
  }
}
```

All handled errors use this envelope, including unknown routes (`404`) and unsupported methods (`405`).
`405` responses keep the standard `Allow` header.

Send `Authorization: Bearer <access_token>` on authenticated requests. Roles are re-read from PostgreSQL
on every request.

### Error envelope

```json
{
  "error": {
    "code": "conflict",
    "message": "This event is sold out or not bookable",
    "details": {}
  }
}
```

Codes: `bad_request`, `validation_error`, `unauthorized`, `forbidden`, `not_found`,
`method_not_allowed`, `conflict`, `internal_error`, `service_unavailable`. `details` is optional.

---

## Enumerations

| Type | Values |
| --- | --- |
| `role` | `attendee`, `organizer`, `ticketing`, `admin` |
| `source` | `manual`, `seoul_api` |
| `access_type` | `free_open`, `free_booking`, `paid` |
| `event.status` | `published`, `postponed`, `cancelled`, `ended` |
| `ticket.status` | `registered`, `attended`, `cancelled` |
| `scan.result` | `accepted`, `duplicate`, `already_used`, `invalid`, `expired` |
| `payment.method` | `simulated_card`, `simulated_kakaopay`, `simulated_naverpay` |
| `payment.status` | `pending`, `success`, `failed`, `refunded` |
| `notification.type` | `event_cancelled`, `event_updated`, `weather_alert`, `booking_confirmed`, `general` |

Event and ticket status names in JSON are lowercase snake_case.

---

## Event shape

```json
{
  "id": "20000000-0000-0000-0000-000000000002",
  "organizer_id": "00000000-0000-0000-0000-000000000002",
  "created_by": "10000000-0000-0000-0000-000000000002",
  "source": "manual",
  "external_id": null,
  "title": "Banpo Bridge Rainbow Fountain Night Run",
  "description": "Free 5K fun run. Booking required, limited slots.",
  "category": "Sports",
  "start_time": "2026-12-03T10:00:00Z",
  "end_time": "2026-12-03T12:00:00Z",
  "venue_name": "Banpo Hangang Park",
  "district": "Seocho-gu",
  "latitude": 37.511,
  "longitude": 126.996,
  "is_outdoor": true,
  "access_type": "free_booking",
  "price": 0,
  "capacity": 100,
  "remaining_capacity": 99,
  "poster_url": null,
  "homepage_url": null,
  "status": "published",
  "rain_risk": false,
  "rain_probability": 10,
  "precipitation_mm": null,
  "weather_checked_at": null,
  "created_at": "...",
  "updated_at": "...",
  "organizer_name": "Hangang Live Productions",
  "interested_count": 0
}
```

`free_open` events always have `capacity: null`, `remaining_capacity: null`, `price: 0`.
`free_booking` requires `capacity > 0` and `price = 0`. `paid` requires `capacity > 0` and `price > 0`.

---

## Public discovery

### `GET /api/v1/events`

| Parameter | Notes |
| --- | --- |
| `q` | Matches title, venue, district, description; max 200 characters |
| `district` | Exact match; max 80 characters |
| `category` | Exact match; `Music`, `Art`, `Festival`, `Outdoors` also match their Seoul CODENAME and seed equivalents; max 80 characters |
| `access_type` | `free_open`, `free_booking`, `paid` |
| `is_outdoor` | `true` / `false` |
| `from`, `to` | Date or RFC 3339; `YYYY-MM-DD` means KST start/end of day |
| `sort` | `soonest` (default), `popular` (interest count), `newest` |
| `page`, `per_page` | Default 1 / 20; `page` is clamped to 1–10,000 and `per_page` to 1–100 |

Only `published`/`postponed` events whose `end_time` has not passed are returned. Response is
`{ "data": [Event], "meta": { "page", "per_page", "total", "total_pages" } }`.

### `GET /api/v1/events/{id}`

Returns one event (including cancelled/ended events, so ticket history still works).

### `GET /api/v1/events/{id}/weather`

```json
{
  "event_id": "...",
  "is_outdoor": true,
  "rain_risk": false,
  "rain_probability": 10,
  "precipitation_mm": null,
  "weather_checked_at": "..."
}
```

### `GET /api/v1/meta/filters`

`{ "districts": [], "categories": [], "access_types": [], "sorts": [] }`

---

## Interests (saved events)

### `POST /api/v1/events/{id}/interest`

Auth required. Idempotent.

```json
{ "event_id": "...", "interested": true, "interested_count": 3 }
```

Returns `409` for non-published events. Any access type can be saved.

### `DELETE /api/v1/events/{id}/interest`

Returns `204`. Idempotent.

---

## Booking and tickets

### `POST /api/v1/events/{id}/book`

Alias: `POST /api/v1/events/{id}/bookings`.

`free_booking`:

```json
{}
```

`paid`:

```json
{ "payment_method": "simulated_card" }
```

`payment_method` is optional and defaults to `simulated_card`. Only simulated methods are supported.

Rules:

- `free_open` returns `409`; use interest instead.
- Event must be `published` and not ended.
- Quota is reserved atomically; sold out returns `409`.
- One active ticket per user/event; duplicate returns `409`.
- Paid bookings create a `payments` row with `status: "success"`.

`201 Created` returns a `TicketView`:

```json
{
  "id": "<ticket-id>",
  "event_id": "...",
  "user_id": "...",
  "status": "registered",
  "booked_at": "...",
  "scanned_at": null,
  "scanned_by": null,
  "cancelled_at": null,
  "updated_at": "...",
  "event": { "...EventBrief..." },
  "payment": {
    "id": "...",
    "ticket_id": "...",
    "user_id": "...",
    "amount": 25000,
    "method": "simulated_card",
    "status": "success",
    "paid_at": "...",
    "created_at": "...",
    "updated_at": "..."
  }
}
```

`ticket_secret` is never included in booking/list responses.

### `DELETE /api/v1/tickets/{id}`

Alias: `DELETE /api/v1/me/bookings/{id}`.

Cancels a `registered` ticket, increments `remaining_capacity`, refunds a successful simulated payment,
and writes a `general` notification. Returns `204`.

### `GET /api/v1/me/tickets?page=1&per_page=20&scope=upcoming`

Paginated `TicketView`s for the current user. Without `scope`: every ticket, newest booking first,
including cancelled/attended history. With `scope` (the My Tickets tabs):

| `scope` | Tickets | Order |
|---|---|---|
| `upcoming` | registered, event not cancelled/ended and not over yet | event start, soonest first |
| `past` | not cancelled, and attended or the event ended/is over | event end, latest first |
| `cancelled` | ticket or event cancelled | newest booking first |

Any other `scope` returns `422`. `GET /api/v1/me/bookings` is an alias.

### `GET /api/v1/me/dashboard`

```json
{
  "active_tickets": [TicketView],
  "interests": [Event],
  "history": [TicketView]
}
```

### `GET /api/v1/me/interests`

Returns the interested events for the current user.

### `GET /api/v1/me/tickets/{id}/qr`

Only the ticket owner. Ticket must be `registered`; event must be published/postponed and not ended.

```json
{
  "ticket_id": "...",
  "ticket_secret": "32-byte-hex",
  "algorithm": "HMAC-SHA256",
  "period_secs": 15,
  "counter": 119721537,
  "token": "<ticket-id>:<64-hex-hmac>",
  "expires_at": "2026-11-28T06:00:30Z",
  "event": { "...EventBrief..." }
}
```

`expires_at` is the end of the next QR window, giving the client one full period of grace.

---

## Dynamic QR protocol (Android)

```
counter = floor(unix_time_seconds / period_secs)      // 15 by default
hmac    = HMAC-SHA256(key = UTF8(ticket_secret), message = ASCII(decimal(counter)))
token   = "<ticket_id>:<lowercase hex hmac>"
```

The HMAC key is the **64-character hex string exactly as returned** by the API (not the 32 decoded
bytes). The message is the decimal counter as ASCII, with no padding. Always emit lowercase hex.

- The attendee app regenerates the token every period; the backend's QR response includes the secret and a
  current token.
- The gate accepts the current window and one adjacent window (±1) for clock skew.
- The server verifies the HMAC against the scan timestamp when syncing; a stale but authentic code
  (up to 40 windows, i.e. roughly 10 minutes at the default 15-second period) is reported as `expired`,
  a forged code/ticket mismatch as `invalid`.
- The secret is a bearer credential for that ticket. Store it with Android
  `EncryptedSharedPreferences`, never log it, and never include it in UI.

---

## Profile, notifications, devices

### `GET /api/v1/me`

```json
{
  "user": { "...User..." },
  "organizer": { "...Organizer or null..." },
  "unread_notifications": 2
}
```

### `PATCH /api/v1/me`

```json
{ "name": "New Name", "photo_url": "https://..." }
```

Fields optional. Send `photo_url: ""` to clear it. `display_name` is accepted as an alias for `name`.

### `POST /api/v1/me/device-tokens`

Alias: `POST /api/v1/me/push-token`.

```json
{ "fcm_token": "<registration-token>", "platform": "android" }
```

Upserts by FCM token for the same user. If the token is already registered to another account, the
request returns `409`; unregister it from the old account first. Response is metadata
`{id, platform, created_at, updated_at}`.

### `DELETE /api/v1/me/device-tokens`

Alias: `DELETE /api/v1/me/push-token`.

```json
{ "fcm_token": "<registration-token>" }
```

Returns `204`.

### `GET /api/v1/me/notifications?unread=true&limit=50`

```json
{
  "data": [
    {
      "id": "...",
      "user_id": "...",
      "event_id": "...",
      "type": "event_cancelled",
      "title": "Event cancelled: ...",
      "body": "...",
      "is_read": false,
      "created_at": "..."
    }
  ],
  "unread": 1
}
```

### `POST /api/v1/me/notifications/{id}/read`

Marks read; returns `204`. Idempotent.

### `POST /api/v1/me/leave-organizer`

Gate staff (`ticketing`) leave their organizer and become `attendee` again; returns the updated `User`.
Other roles get `409` (organizers ask an admin to remove their access).

### `GET /api/v1/geo/search?q=seoul%20plaza`

Signed-in users. Venue/address search through Kakao Local (the server holds `KAKAO_REST_API_KEY`).
Returns `[{ "name", "address", "district", "latitude", "longitude" }]`; `503` when the key is not
configured, `422` for an empty or over-100-character `q`.

---

## Organizer endpoints

An organizer account must belong to an `organizers` row. Organizers may only manage events whose
`organizer_id` matches their own; admins can manage all **event-scoped** organizer routes. Organizer
profile, staff management, and event creation require an actual organizer account (admins receive
`403`). Event-scoped organizer routes return `403` for non-organizer roles and `404` for another
organizer's event (anti-enumeration).

### `GET /api/v1/organizer/profile`

Returns the organizer row.

### `PUT /api/v1/organizer/profile`

```json
{
  "name": "Hangang Live Productions",
  "certification_number": "123-45-67890",
  "support_email": "support@example.com",
  "support_phone": "02-1234-5678"
}
```

### `POST /api/v1/organizer/events`

```json
{
  "title": "Hangang Moonlight Market",
  "description": "Night market with food trucks",
  "category": "Festival",
  "start_time": "2026-12-01T09:00:00Z",
  "end_time": "2026-12-01T13:00:00Z",
  "venue_name": "Yeouido Hangang Park",
  "district": "Yeongdeungpo-gu",
  "latitude": 37.5284,
  "longitude": 126.9327,
  "is_outdoor": true,
  "access_type": "free_booking",
  "price": 0,
  "capacity": 100,
  "poster_url": null,
  "homepage_url": null
}
```

Rules:

- `title`, `category`, `venue_name`, `start_time`, `end_time`, `access_type` required.
- `end_time >= start_time`; event must end in the future.
- `free_open`: no capacity, `price = 0`.
- `free_booking`: both `capacity > 0` and `price = 0`.
- `paid`: both `capacity > 0` and `price > 0`.
- `latitude`/`longitude` must be supplied together and in range.
- New manual events are created `published`; `remaining_capacity` starts at `capacity` for ticketed events.

Returns `201` with the event.

### `GET /api/v1/organizer/events?status=published&page=1&per_page=20`

Own events (admin: all events), newest start first.

### `GET /api/v1/organizer/events/{id}`

Own event detail.

### `PATCH /api/v1/organizer/events/{id}`

Any subset of the creation fields plus `status` (`published` or `postponed`).

- `access_type` cannot change.
- Capacity can be increased/reduced, but not below sold seats.
- Price/status rules are revalidated.
- Title/time/venue/district/coordinates/outdoor changes (or setting `postponed`) queue
  `event_updated` notifications for ticket holders and interested users.
- Cancelled/ended events cannot be edited. Use the cancel endpoint.

### `POST /api/v1/organizer/events/{id}/cancel`

```json
{ "reason": "Severe weather warning" }
```

Atomically:

1. Sets event status `cancelled`.
2. Cancels `registered` tickets (attended history is preserved).
3. Refunds successful simulated payments.
4. Queues `event_cancelled` notifications for ticket holders and interested users.

Idempotent. Ended events return `409`.

### `GET /api/v1/organizer/events/{id}/attendees?status=registered&page=1&per_page=50`

Returns a paginated `Page<AttendeeRow>`:

```json
{
  "data": [
    {
      "ticket_id": "...",
      "user_id": "...",
      "name": "Kim Minji",
      "email": "attendee1@example.com",
      "status": "registered",
      "booked_at": "...",
      "scanned_at": null,
      "amount": null,
      "payment_status": null
    }
  ],
  "meta": { "page": 1, "per_page": 50, "total": 1, "total_pages": 1 }
}
```

### `GET /api/v1/organizer/staff`

Lists organizer and ticketing accounts belonging to the organizer.

### `POST /api/v1/organizer/staff`

```json
{ "email": "gate2@hanganglive.example" }
```

The user must already exist (signed in once) and must not belong to another organizer or be an admin.
Sets their role to `ticketing` for this organizer and sends them a `general` notification (inbox + push)
naming the organizer, so they can leave with `POST /me/leave-organizer` if they don't know it. Returns `201`.

### `DELETE /api/v1/organizer/staff/{user_id}`

Removes a ticketing staff member from the organizer (role back to `attendee`). Returns `204`.

---

## Ticketing / event-day gate endpoints

Requires role `ticketing` or `organizer` belonging to the event's organizer, or admin.

### `GET /api/v1/ticketing/events`

Upcoming/ongoing events for the caller's organizer (includes events that ended within the last day,
max 200). Admin sees all.

### `GET /api/v1/ticketing/events/{id}/tickets`

The offline manifest. Cache this while online:

```json
{
  "event": { "...EventBrief..." },
  "tickets": [
    {
      "id": "<ticket-id>",
      "ticket_secret": "<32-byte-hex>",
      "status": "registered",
      "scanned_at": null
    }
  ]
}
```

Only `registered` and `attended` tickets are included. Store the secrets in the scanner's encrypted
Room DB; never display them.

### `GET /api/v1/ticketing/events/{id}/stats`

```json
{
  "event_id": "...",
  "checked_in": 47,
  "not_yet": 73,
  "total": 120,
  "server_time": "..."
}
```

### `POST /api/v1/ticketing/events/{id}/check-in`

Online scan:

```json
{ "qr_token": "<ticket-id>:<hmac>", "device_id": "pixel-7-gate-a" }
```

For an authenticated, valid event request, returns `200` with the scan row, including ticket denials.
Auth, validation, unknown-event, and body errors still return their normal 4xx status before a scan is
recorded:

```json
{
  "id": "<scan-id>",
  "client_scan_id": "<server UUID>",
  "ticket_id": "...",
  "event_id": "...",
  "scanner_user_id": "...",
  "device_id": "pixel-7-gate-a",
  "result": "accepted",
  "scanned_at": "...",
  "synced_at": "..."
}
```

### `POST /api/v1/ticketing/events/{id}/scans`

Offline batch sync, max **200** per request:

```json
{
  "device_id": "pixel-7-gate-a",
  "scans": [
    {
      "client_scan_id": "9b2f...-uuid",
      "ticket_id": "<ticket-id>",
      "qr_token": "<ticket-id>:<hmac>",
      "scanned_at": "2026-12-01T09:01:02Z"
    }
  ]
}
```

- `client_scan_id` **must be a UUID** (matches `ticket_scans.client_scan_id`); reuse it when retrying.
- `ticket_id` may be omitted if the token prefix contains it.
- `qr_token` is required for accepted scans; the server verifies it with the stored ticket secret.
- The server applies the **earliest scan wins** rule:
  - first valid scan → `accepted`, ticket becomes `attended`;
  - a later offline scan of an already-attended ticket → `duplicate`;
  - an online check-in of an already-attended ticket → `already_used`;
  - an earlier scan arriving late may update `scanned_at` and is recorded as `accepted`;
  - cancelled tickets/unknown tickets/event mismatch → `invalid`;
  - an authentic code up to 10 minutes stale → `expired`; older codes → `invalid`;
- `client_scan_id` is unique; replaying it for the same event returns the original row. Reusing another
  event's `client_scan_id` returns `409 conflict` without exposing the other scan row.
- Timestamps more than 7 days old or more than 5 minutes in the future are replaced with server time.

Response:

```json
{ "synced": 1, "results": [ { "...scan row..." } ] }
```

---

## Admin endpoints

Requires `admin`.

### `PATCH /api/v1/admin/users/{id}/role`

```json
{ "role": "ticketing", "organizer_id": "00000000-0000-0000-0000-000000000002" }
```

`organizer_id` is required for `organizer`/`ticketing` unless the target already belongs to an organizer;
it must be null/omitted for `attendee`/`admin`. Admins cannot remove their own admin role.
A user who already belongs to a different organizer returns `409`: remove their access first, so nobody
is moved between agencies silently. Every change is logged (admin, target, old and new role).

### `GET /api/v1/admin/users?q=kim&role=ticketing&organizer_id=...&page=1&per_page=20`

Admin only. Paginated `Page<User>`, newest first. `q` matches part of the email or name
(case-insensitive, 2–100 characters, `%`/`_` matched literally); `role` and `organizer_id` filter.

### `GET /api/v1/admin/organizers`

At most 200 organizers (system organizer first, then name).

### `POST /api/v1/admin/organizers`

```json
{
  "name": "Hangang Live Productions",
  "certification_number": "123-45-67890",
  "support_email": "support@example.com",
  "support_phone": "02-1234-5678"
}
```

Creates an organizer; the name must be unique. Returns `201`. Use this before assigning an
`organizer`/`ticketing` user through `PATCH /admin/users/{id}/role`.

### `POST /api/v1/admin/sync/seoul`

Starts an asynchronous Seoul Open Data Plaza import; `202 Accepted`. Requires
`SEOUL_OPEN_API_KEY`. A cluster-wide advisory lock prevents concurrent imports.

### `POST /api/v1/admin/sync/weather`

Starts an asynchronous Open-Meteo refresh for outdoor events in the next 48 hours; `202 Accepted`.

### `GET /api/v1/admin/sync-runs`

Latest 50 ingestion runs (backend `sync_runs` table).

### `GET /api/v1/admin/stats`

Counts for users, organizers, published/postponed events, active/attended tickets, interests, and unread
notifications.

---

## Health

- `GET /health` — process liveness.
- `GET /ready` — verifies PostgreSQL and reports integration configuration:

```json
{
  "status": "ready",
  "database": true,
  "firebase_auth_configured": true,
  "fcm_configured": false,
  "version": "0.1.0"
}
```

---

## Demo flow

1. Organizer logs in and creates a `free_booking` event.
2. Attendee books it → ticket + QR secret.
3. Ticketing staff downloads the event manifest while online.
4. Attendee shows the rotating QR; staff scans online or offline.
5. Staff syncs the batch; duplicate scans are reported, not double-counted.
6. Organizer cancels the event; ticket holders and interested users get an inbox notification and
   simulated payments are refunded.

`scripts/smoke.sh` executes this flow end-to-end.
