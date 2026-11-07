# WesClass Backend API Contract

Base URL (local): `http://localhost:8080`
Versioned prefix: `/api/v1`

All request and response bodies are JSON. Timestamps are ISO-8601 / RFC 3339 in UTC.
Event display should convert to `Asia/Seoul` (UTC+9, no daylight saving).

---

## Authentication

Two login paths are supported:

1. **Firebase (production / Android Google login)** — the Android client obtains a Firebase ID token,
   then exchanges it:

   ```http
   POST /api/v1/auth/firebase
   Content-Type: application/json

   { "id_token": "<firebase-id-token>" }
   ```

2. **Dev login (QA only)** — requires `DEV_AUTH_ENABLED=true`:

   ```http
   POST /api/v1/auth/dev
   Content-Type: application/json

   { "email": "organizer@wesclass.dev", "display_name": "Demo Organizer", "role": "organizer" }
   ```

   `role` is one of `user`, `organizer`, `handler`, `admin`. Admin is only allowed for emails listed
   in `ADMIN_EMAILS`.

Both return:

```json
{
  "access_token": "<jwt>",
  "token_type": "Bearer",
  "expires_in": 86400,
  "user": {
    "id": "8d1d206c-87ae-40b1-bedd-b8f16c84edb7",
    "email": "organizer@wesclass.dev",
    "display_name": "Demo Organizer",
    "photo_url": null,
    "role": "organizer",
    "is_active": true,
    "created_at": "2026-11-07T11:20:55.249094Z",
    "updated_at": "2026-11-07T11:20:55.249094Z"
  }
}
```

Send the JWT on every authenticated request:

```http
Authorization: Bearer <access_token>
```

JWTs are HS256, 24 h by default. Roles are re-read from PostgreSQL on every request, so role changes
and account deactivation take effect immediately.

### Error envelope

Every handled error uses the same shape:

```json
{
  "error": {
    "code": "conflict",
    "message": "This event is sold out",
    "details": {}
  }
}
```

`details` is optional. Stable `code` values include: `bad_request`, `validation_error`, `unauthorized`,
`forbidden`, `not_found`, `conflict`, `internal_error`, `service_unavailable`.

---

## Enumerations

| Type | Values |
| --- | --- |
| `role` | `user`, `organizer`, `handler`, `admin` |
| `event_status` | `draft`, `published`, `cancelled`, `completed` |
| `booking_status` | `confirmed`, `cancelled`, `checked_in` |
| `ticket_status` | `active`, `checked_in`, `cancelled`, `revoked` |
| `scan_result` | `accepted`, `duplicate`, `rejected`, `invalid` |
| `notification.kind` | `booking_confirmed`, `booking_cancelled`, `event_cancelled`, `event_updated`, `weather_alert`, `system` |
| `weather.risk` | `low`, `moderate`, `high`, `unknown` |

---

## Pagination

List endpoints accept `page` (default `1`) and `per_page` (default `20`, max `100`) and return:

```json
{
  "data": [],
  "meta": { "page": 1, "per_page": 20, "total": 42, "total_pages": 3 }
}
```

Notification and gate-list endpoints use their own compact shapes, documented below.

---

## Public discovery

### `GET /api/v1/events`

Query parameters:

| Parameter | Type | Notes |
| --- | --- | --- |
| `q` | string | Matches title, venue, address, description (case-insensitive) |
| `district` | string | Exact match, e.g. `Jung-gu` |
| `category` | string | Exact match, e.g. `Music` |
| `is_free` | boolean | `true` / `false` |
| `from` | date / RFC 3339 | Overlap start, interpreted as KST start-of-day for `YYYY-MM-DD` |
| `to` | date / RFC 3339 | Event start must be before this, KST end-of-day for dates |
| `sort` | string | `soonest` (default), `popular`, `newest` |
| `page`, `per_page` | int | Pagination |

Only `published` events that have not ended are returned. Each event includes `booked_count`,
`weather_risk`, and computed `remaining_capacity`.

```bash
curl 'http://localhost:8080/api/v1/events?district=Jung-gu&is_free=true&sort=popular'
```

### `GET /api/v1/events/{id}`

Returns an `EventResponse`. Non-draft events are visible, including cancelled/completed events so the
client can show status and cancellation reasons. Drafts return `404`.

```json
{
  "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
  "organizer_id": "11111111-1111-4111-8111-111111111111",
  "title": "Seoul Jazz Night",
  "description": "...",
  "category": "Music",
  "venue_name": "Seoul Plaza",
  "address": "Seoul Plaza, Jung-gu, Seoul",
  "district": "Jung-gu",
  "latitude": 37.5663,
  "longitude": 126.9779,
  "starts_at": "2026-11-09T10:00:00Z",
  "ends_at": "2026-11-09T12:30:00Z",
  "is_free": true,
  "price_krw": 0,
  "capacity": 200,
  "image_url": "https://...",
  "source_url": null,
  "status": "published",
  "cancellation_reason": null,
  "created_at": "2026-11-07T11:20:30Z",
  "updated_at": "2026-11-07T11:20:30Z",
  "booked_count": 12,
  "weather_risk": "low",
  "remaining_capacity": 188,
  "organizer": {
    "id": "11111111-1111-4111-8111-111111111111",
    "display_name": "WesClass Events",
    "organization_name": "WesClass Events",
    "verified": true
  },
  "weather": {
    "id": "...",
    "event_id": "...",
    "fetched_at": "...",
    "forecast_for": "2026-11-09T10:00:00Z",
    "temperature_c": 14.0,
    "apparent_temperature_c": 13.0,
    "precipitation_probability": 20,
    "precipitation_mm": 0.0,
    "weather_code": 1,
    "wind_speed_kmh": 7.0,
    "risk": "low",
    "summary": "Clear skies expected...",
    "hourly": []
  }
}
```

`organizer` and `weather` are omitted when unavailable.

### `GET /api/v1/events/{id}/weather`

```json
{ "event_id": "...", "weather": { "...": "..." } }
```

Returns `404` if no forecast has been fetched yet.

### `GET /api/v1/meta/filters`

Returns distinct filter values for the discovery UI.

---

## Profile, notifications, devices

### `GET /api/v1/me`

```json
{
  "user": { "...": "..." },
  "organizer_profile": { "...": "..." },
  "unread_notifications": 3
}
```

`organizer_profile` is `null` for non-organizers.

### `PATCH /api/v1/me`

```json
{ "display_name": "New Name", "photo_url": "https://..." }
```

Both fields are optional. Send `photo_url: ""` to clear the photo.

### `POST /api/v1/me/push-token`

```json
{ "token": "<fcm-registration-token>", "platform": "android" }
```

Upserts and reactivates the token. Response includes token metadata (the raw token is not echoed).

### `DELETE /api/v1/me/push-token`

```json
{ "token": "<fcm-registration-token>" }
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
      "kind": "event_cancelled",
      "title": "Event cancelled: Seoul Jazz Night",
      "body": "...",
      "data": { "reason": "Weather emergency" },
      "read_at": null,
      "created_at": "2026-11-07T11:21:30Z"
    }
  ],
  "unread": 1
}
```

### `POST /api/v1/me/notifications/{id}/read`

Returns `204`. Idempotent.

---

## Booking and tickets

### `POST /api/v1/events/{id}/bookings`

Free event:

```json
{}
```

Paid event (simulated payment only; real gateways are out of scope):

```json
{ "payment_method": "simulated" }
```

Rules:

- Event must be `published` and not started.
- Capacity is enforced under a row lock; sold-out returns `409 conflict`.
- One active booking per user/event; duplicate returns `409`.
- A paid event (`price_krw > 0`) requires `"simulated"` and records
  `payment_status: "simulated_paid"` with a `SIM-<uuid>` reference.
- Creates the booking, the ticket, and a `booking_confirmed` notification atomically.

`201 Created`:

```json
{
  "id": "<booking-id>",
  "event_id": "...",
  "user_id": "...",
  "status": "confirmed",
  "payment_status": "not_required",
  "payment_ref": null,
  "booked_at": "...",
  "cancelled_at": null,
  "created_at": "...",
  "updated_at": "...",
  "event": { "...EventBrief..." },
  "ticket": {
    "id": "<ticket-id>",
    "booking_id": "...",
    "event_id": "...",
    "user_id": "...",
    "status": "active",
    "checked_in_at": null,
    "checked_in_by": null,
    "created_at": "...",
    "updated_at": "..."
  }
}
```

### `GET /api/v1/me/bookings?page=1&per_page=20`

Paginated `BookingView`s (same shape as above), newest first, including cancelled bookings.

### `DELETE /api/v1/me/bookings/{id}`

Cancels while the event has not started. Cancels the ticket, frees capacity, and queues a
`booking_cancelled` notification. Returns `204`.

### `GET /api/v1/me/tickets?page=1&per_page=20`

Paginated `TicketView`s:

```json
{
  "id": "<ticket-id>",
  "...": "ticket fields",
  "event": { "...EventBrief..." }
}
```

### `GET /api/v1/me/tickets/{id}/qr?ttl=120`

Only the ticket owner, with an active ticket + confirmed booking + active event, can fetch this.
`ttl` is optional and clamped to `30..300` seconds (default `120`).

```json
{
  "token": "eyJ2IjoxLCJ0aWQiOi...",
  "expires_at": "2026-11-09T10:02:00Z",
  "ttl_secs": 120,
  "algorithm": "Ed25519",
  "key_id": "9f2c...",
  "public_key": "K3f...",
  "event": { "...EventBrief..." }
}
```

The Android app should refresh the QR shortly before it expires. The token is bound to the ticket and
event; it is not a login credential.

---

## Organizer endpoints

Organizer endpoints require role `organizer` (admins are also allowed).

### `PUT /api/v1/organizer/profile`

```json
{
  "organization_name": "WesClass Events",
  "contact_email": "hello@example.com",
  "description": "Independent event organizer"
}
```

### `POST /api/v1/organizer/events`

```json
{
  "title": "Seoul Jazz Night",
  "description": "Open-air jazz at Seoul Plaza",
  "category": "Music",
  "venue_name": "Seoul Plaza",
  "address": "Seoul Plaza, Jung-gu, Seoul",
  "district": "Jung-gu",
  "latitude": 37.5663,
  "longitude": 126.9779,
  "starts_at": "2026-11-09T10:00:00Z",
  "ends_at": "2026-11-09T12:30:00Z",
  "is_free": true,
  "price_krw": 0,
  "capacity": 200,
  "image_url": "https://...",
  "source_url": "https://..."
}
```

Creates a `draft`. Rules:

- `title`, `venue_name`, `address`, `starts_at` are required.
- `starts_at` must be in the future; `ends_at` must be after it.
- `latitude`/`longitude` must be supplied together and in range (needed for weather).
- Free events must have `price_krw = 0`; paid events must have `price_krw > 0`.
- `capacity`, when present, must be positive.

Returns `201` with the event (draft). Weather is not fetched until the event is published.

### `GET /api/v1/organizer/events?status=published&page=1&per_page=20`

Own events, including drafts. Filter by `status` when useful.

### `GET /api/v1/organizer/events/{id}`

Own event detail with capacity and weather.

### `PATCH /api/v1/organizer/events/{id}`

Any subset of the creation fields. `ends_at` cannot be cleared. Published events can be edited before
they start; time/venue/title changes queue `event_updated` notifications to attendees. Capacity cannot
be reduced below the active booking count. Cancelled events cannot be edited.

### `POST /api/v1/organizer/events/{id}/publish`

Validates title/venue/start time and capacity, then marks the event `published`. Idempotent for
already-published events. Returns the event.

### `POST /api/v1/organizer/events/{id}/cancel`

```json
{ "reason": "Severe weather warning" }
```

Atomically:

1. Marks the event `cancelled` and stores the reason.
2. Cancels all active bookings and tickets.
3. Marks simulated payments as `simulated_refunded`.
4. Queues one `event_cancelled` notification per attendee.

Cancelling twice is idempotent. Completed events return `409`.

### `GET /api/v1/organizer/events/{id}/attendees?status=confirmed&page=1&per_page=50`

Paginated attendee rows:

```json
{
  "booking_id": "...",
  "booking_status": "confirmed",
  "payment_status": "not_required",
  "booked_at": "...",
  "user_id": "...",
  "display_name": "Demo Visitor",
  "email": "user@example.com",
  "ticket_id": "...",
  "ticket_status": "active",
  "checked_in_at": null
}
```

`status` filters on booking status (`confirmed`, `cancelled`, `checked_in`).

### `POST /api/v1/organizer/events/{id}/handlers`

```json
{ "email": "handler@example.com", "gate_id": "gate-A" }
```

The handler must already have the `handler` role. `gate_id` defaults to `gate-1`. Re-assigning the same
handler/gate is idempotent. Returns `201` with the assignment.

### `DELETE /api/v1/organizer/events/{id}/handlers/{handler_id}`

Removes all gate assignments for that handler on the event. Returns `204`.

---

## Event-day gate endpoints

Gate endpoints require role `handler` (admins are allowed). A handler must be assigned to an event by
its organizer before scanning.

### `GET /api/v1/gate/events`

Events assigned to the current handler, with the handler's `gate_ids`.

```json
[
  {
    "event": { "...EventBrief..." },
    "gate_ids": ["gate-A"]
  }
]
```

Admins see upcoming published events with `gate_ids: ["admin"]`.

### `GET /api/v1/gate/events/{id}/config`

Download this **while online** and cache it on the device:

```json
{
  "event": { "...EventBrief..." },
  "gate_ids": ["gate-A"],
  "qr": {
    "algorithm": "Ed25519",
    "key_id": "9f2c8d...",
    "public_key": "K3f...base64url-32-bytes...",
    "ttl_secs": 120,
    "clock_skew_secs": 60
  },
  "offline": {
    "supported": true,
    "max_batch_size": 200,
    "guidance": "Cache this public key while online..."
  },
  "server_time": "2026-11-09T09:58:00Z"
}
```

The device must persist `public_key` (raw Ed25519, base64url without padding) and `key_id`.

### QR token format (for the Android verifier)

`token = base64url_no_pad(payload_json) + "." + base64url_no_pad(signature)`

`payload_json`:

```json
{
  "v": 1,
  "tid": "<ticket-uuid>",
  "eid": "<event-uuid>",
  "iat": 1794050400,
  "exp": 1794050520,
  "jti": "<unique-token-uuid>"
}
```

Verification steps on the device (offline):

1. Split on the single `.`.
2. Base64url-decode both parts.
3. Verify the Ed25519 signature over the exact payload bytes with `qr.public_key`.
4. Check `v == 1`, `eid` matches the gate's event, `exp + 60 >= device_now`, and `iat - 60 <= device_now`.
5. Show the ticket ID/result to the handler and store the raw token + `client_scan_id` locally.

The device cannot know whether a ticket was cancelled after the key was cached. The backend resolves
that during sync; accept that offline result may be overridden by the sync response.

### `POST /api/v1/gate/events/{id}/check-in`

Online scan:

```json
{ "qr_token": "<token>", "gate_id": "gate-A", "device_id": "pixel-7-gate-a" }
```

Returns `200` for every processed scan, including denials, so the UI can display the reason:

```json
{
  "id": "<scan-id>",
  "client_scan_id": "online-...",
  "ticket_id": "<ticket-id>",
  "event_id": "...",
  "gate_id": "gate-A",
  "device_id": "pixel-7-gate-a",
  "scanned_at": "2026-11-09T10:00:01Z",
  "synced_at": "2026-11-09T10:00:01Z",
  "result": "accepted",
  "reason": null,
  "offline": false
}
```

`result`: `accepted`, `duplicate`, `rejected`, `invalid`.

Check-in opens **12 hours before** `event.starts_at` and closes **12 hours after** `event.ends_at`
(or 12 hours after a four-hour default window when `ends_at` is absent). Scans outside that window are
recorded as `rejected` with reason `Outside the event check-in window`. The Android gate should use the
same rule for offline decisions.

### `POST /api/v1/gate/events/{id}/scans/sync`

Batch offline scans, max **200** per request. The client generates a stable `client_scan_id` per scan and
must reuse it when retrying.

```json
{
  "device_id": "pixel-7-gate-a",
  "scans": [
    {
      "client_scan_id": "device-uuid-000123",
      "qr_token": "<token>",
      "scanned_at": "2026-11-09T10:00:01Z",
      "gate_id": "gate-A"
    }
  ]
}
```

Response:

```json
{
  "synced": 1,
  "results": [ { "...same ScanView shape..." } ]
}
```

Idempotency and conflict rules:

- `client_scan_id` is unique in PostgreSQL; replaying it returns the original result.
- The same ticket scanned twice returns `duplicate`.
- A token from a different event, an unknown ticket, a cancelled booking, or an inactive event returns
  `rejected`.
- A bad signature, malformed token, or expired token returns `invalid`.
- The token is verified against `scanned_at`, not sync time, so delayed offline syncs are supported.
  Timestamps more than 7 days old or more than 5 minutes in the future are replaced with server time.
- Scans are applied in one transaction; a database failure rolls back the batch and the client can retry
  the same `client_scan_id`s safely.

### `GET /api/v1/gate/events/{id}/stats`

```json
{
  "event_id": "...",
  "gate_ids": ["gate-A"],
  "total_attendees": 120,
  "checked_in": 47,
  "remaining": 73,
  "scans_last_hour": 52,
  "server_time": "..."
}
```

---

## Admin endpoints

Require role `admin`. Admin accounts are assigned by `ADMIN_EMAILS` on login or by another admin.

### `PATCH /api/v1/admin/users/{id}/role`

```json
{ "role": "handler" }
```

Promotes/demotes a user. Admins cannot remove their own admin role. Promoting to `organizer` creates a
default organizer profile if missing.

### `POST /api/v1/admin/sync/seoul`

Starts an asynchronous Seoul Open Data Plaza import. `202 Accepted`:

```json
{ "status": "started", "source": "seoul_open_data" }
```

Requires `SEOUL_OPEN_API_KEY`. If a sync is already running (cluster-wide advisory lock), the run is
skipped and the existing run continues.

### `POST /api/v1/admin/sync/weather`

Starts an asynchronous Open-Meteo refresh for events starting within 72 hours. `202 Accepted`.

### `GET /api/v1/admin/sync-runs`

Latest 50 ingestion runs, including counts and errors.

### `GET /api/v1/admin/stats`

Platform counters: users, published events, active bookings, checked-in tickets, pending/failed
notifications.

---

## Health

- `GET /health` — process liveness, no DB access.
- `GET /ready` — verifies `SELECT 1` against PostgreSQL.

---

## Typical demo flow

```bash
# 1. Organizer logs in and creates/publishes an event
# 2. Organizer assigns handler@wesclass.dev to gate-A
# 3. Visitor books, opens the ticket and refreshes the QR
# 4. Handler downloads gate config (public key), scans online or offline
# 5. Handler syncs the batch; duplicates are reported, not double-counted
# 6. Organizer cancels the event; attendees receive an in-app cancellation notification
```

`scripts/smoke.sh` executes this flow end-to-end and asserts each step.
