-- =====================================================================
-- SeoRoute - Initial PostgreSQL schema
-- Owner  : Database Engineer (Riodino)
-- Target : PostgreSQL 14+  (gen_random_uuid() is built-in since PG13)
-- Format : compatible with sqlx migrations (`sqlx migrate run`)
--
-- Conventions
--   * Primary keys are UUID.
--   * All timestamps are TIMESTAMPTZ (stored in UTC, shown in Asia/Seoul).
--   * "Enum-like" columns use TEXT + CHECK instead of Postgres ENUM types,
--     so the Rust side can map them as plain String without custom types.
--   * Money is stored as INTEGER in KRW (Korean won has no decimals).
-- =====================================================================

-- ---------------------------------------------------------------------
-- Helper: keep updated_at fresh on every UPDATE
-- ---------------------------------------------------------------------
CREATE OR REPLACE FUNCTION set_updated_at()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;


-- ---------------------------------------------------------------------
-- 1. organizers
--    Event organizer / agency (e.g. "Seoul City", a private EO).
--    is_system = TRUE marks the built-in organizer that owns events
--    imported from Seoul Open Data Plaza (culturalEventInfo).
-- ---------------------------------------------------------------------
CREATE TABLE organizers (
    id                    UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name                  TEXT        NOT NULL,
    certification_number  TEXT,                       -- company certification / business reg. no.
    support_email         TEXT,
    support_phone         TEXT,
    is_system             BOOLEAN     NOT NULL DEFAULT FALSE,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT organizers_name_unique UNIQUE (name)
);

CREATE TRIGGER trg_organizers_updated_at
    BEFORE UPDATE ON organizers
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 2. users
--    Every account (all roles). Identity comes from Firebase Auth;
--    firebase_uid links the Firebase account to this row.
--
--    role:
--      attendee  - normal user (self-register via Google / email)
--      organizer - event organizer admin, belongs to one organizer
--      ticketing - event-day gate staff, belongs to one organizer
--                  (organizer_id is copied from the organizer who created it)
--      admin     - application admin (hardcoded / seeded), sees everything
-- ---------------------------------------------------------------------
CREATE TABLE users (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    firebase_uid   TEXT        NOT NULL,
    email          TEXT        NOT NULL,
    name           TEXT        NOT NULL,
    photo_url      TEXT,
    role           TEXT        NOT NULL DEFAULT 'attendee',
    organizer_id   UUID        REFERENCES organizers(id) ON DELETE CASCADE,
    is_active      BOOLEAN     NOT NULL DEFAULT TRUE,
    last_login_at  TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT users_firebase_uid_unique UNIQUE (firebase_uid),
    CONSTRAINT users_email_unique        UNIQUE (email),
    CONSTRAINT users_role_check
        CHECK (role IN ('attendee', 'organizer', 'ticketing', 'admin')),
    -- organizer & ticketing accounts MUST belong to an organizer,
    -- attendee & admin accounts MUST NOT.
    CONSTRAINT users_role_organizer_check CHECK (
        (role IN ('organizer', 'ticketing') AND organizer_id IS NOT NULL)
        OR
        (role IN ('attendee', 'admin') AND organizer_id IS NULL)
    )
);

CREATE INDEX idx_users_organizer_id ON users (organizer_id);

CREATE TRIGGER trg_users_updated_at
    BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 3. events
--
--    source:
--      manual    - created by an organizer in the app
--      seoul_api - imported from Seoul Open Data Plaza (culturalEventInfo)
--
--    access_type:
--      free_open    - free, no booking, user can only press "Interested"
--                     -> capacity / remaining_capacity are NULL (unlimited)
--      free_booking - free but needs a ticket (QR)  -> capacity required
--      paid         - paid ticket (simulated payment) -> capacity + price required
--
--    status:
--      published - visible & active
--      postponed - date/time changed (users get notified)
--      cancelled - cancelled (users get notified)
--      ended     - already finished
--
--    Weather fields are written by the Rust scheduler (Open-Meteo)
--    only for is_outdoor = TRUE events.
-- ---------------------------------------------------------------------
CREATE TABLE events (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    organizer_id         UUID        NOT NULL REFERENCES organizers(id) ON DELETE CASCADE,
    created_by           UUID        REFERENCES users(id) ON DELETE SET NULL,

    source               TEXT        NOT NULL DEFAULT 'manual',
    external_id          TEXT,                    -- id/key from Seoul API (NULL for manual)

    title                TEXT        NOT NULL,
    description          TEXT,
    category             TEXT        NOT NULL,    -- e.g. Concert, Festival, Exhibition ...
    start_time           TIMESTAMPTZ NOT NULL,
    end_time             TIMESTAMPTZ NOT NULL,    -- = start_time + duration for one-day events

    venue_name           TEXT        NOT NULL,
    district             TEXT,                    -- 자치구, e.g. "Yeongdeungpo-gu"
    latitude             DOUBLE PRECISION,
    longitude            DOUBLE PRECISION,
    is_outdoor           BOOLEAN     NOT NULL DEFAULT FALSE,

    access_type          TEXT        NOT NULL,
    price                INTEGER     NOT NULL DEFAULT 0,   -- KRW
    capacity             INTEGER,                          -- NULL = unlimited
    remaining_capacity   INTEGER,                          -- NULL = unlimited

    poster_url           TEXT,
    homepage_url         TEXT,
    status               TEXT        NOT NULL DEFAULT 'published',

    -- weather (Open-Meteo)
    rain_risk            BOOLEAN     NOT NULL DEFAULT FALSE,
    rain_probability     SMALLINT,                -- 0..100 (%)
    precipitation_mm     NUMERIC(5,1),
    weather_checked_at   TIMESTAMPTZ,

    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT events_source_check
        CHECK (source IN ('manual', 'seoul_api')),
    CONSTRAINT events_external_id_check CHECK (
        (source = 'manual'    AND external_id IS NULL) OR
        (source = 'seoul_api' AND external_id IS NOT NULL)
    ),
    CONSTRAINT events_access_type_check
        CHECK (access_type IN ('free_open', 'free_booking', 'paid')),
    CONSTRAINT events_status_check
        CHECK (status IN ('published', 'postponed', 'cancelled', 'ended')),
    CONSTRAINT events_time_check
        CHECK (end_time >= start_time),
    CONSTRAINT events_coordinates_check CHECK (
        (latitude IS NULL AND longitude IS NULL) OR
        (latitude BETWEEN -90 AND 90 AND longitude BETWEEN -180 AND 180)
    ),
    -- price rules
    CONSTRAINT events_price_check CHECK (
        (access_type = 'paid' AND price > 0) OR
        (access_type <> 'paid' AND price = 0)
    ),
    -- capacity rules (quota)
    CONSTRAINT events_capacity_check CHECK (
        (access_type = 'free_open'
            AND capacity IS NULL AND remaining_capacity IS NULL)
        OR
        (access_type IN ('free_booking', 'paid')
            AND capacity > 0
            AND remaining_capacity BETWEEN 0 AND capacity)
    ),
    CONSTRAINT events_rain_probability_check
        CHECK (rain_probability IS NULL OR rain_probability BETWEEN 0 AND 100)
);

-- one row per Seoul API record (enables idempotent UPSERT during sync)
CREATE UNIQUE INDEX uq_events_source_external_id
    ON events (source, external_id) WHERE external_id IS NOT NULL;

CREATE INDEX idx_events_organizer_id   ON events (organizer_id);
CREATE INDEX idx_events_start_time     ON events (start_time);
CREATE INDEX idx_events_status_start   ON events (status, start_time);
CREATE INDEX idx_events_access_type    ON events (access_type);
CREATE INDEX idx_events_category       ON events (category);
-- used by the weather scheduler: "outdoor events in the next 24-48h"
CREATE INDEX idx_events_outdoor_upcoming
    ON events (start_time) WHERE is_outdoor = TRUE AND status = 'published';

CREATE TRIGGER trg_events_updated_at
    BEFORE UPDATE ON events
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 4. event_interests
--    "Interested" button for free_open events (no ticket, no quota).
--    Composite PK = a user can be interested in an event only once.
-- ---------------------------------------------------------------------
CREATE TABLE event_interests (
    user_id     UUID        NOT NULL REFERENCES users(id)  ON DELETE CASCADE,
    event_id    UUID        NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (user_id, event_id)
);

CREATE INDEX idx_event_interests_event_id ON event_interests (event_id);


-- ---------------------------------------------------------------------
-- 5. tickets
--    Created when a user books a free_booking / paid event.
--
--    ticket_secret: random 32-byte value (hex encoded) generated by the
--    backend. The Android app stores it in EncryptedSharedPreferences and
--    builds the dynamic QR:  ticket_id : HMAC-SHA256(secret, floor(unix/15)).
--    The scanner downloads (ticket_id, secret, status) to its local Room DB
--    to validate offline.
--
--    status:
--      registered - booked, not used yet
--      attended   - already scanned at the gate
--      cancelled  - cancelled by user or because the event was cancelled
-- ---------------------------------------------------------------------
CREATE TABLE tickets (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id       UUID        NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    user_id        UUID        NOT NULL REFERENCES users(id)  ON DELETE CASCADE,
    ticket_secret  TEXT        NOT NULL,
    status         TEXT        NOT NULL DEFAULT 'registered',
    booked_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    scanned_at     TIMESTAMPTZ,
    scanned_by     UUID        REFERENCES users(id) ON DELETE SET NULL,
    cancelled_at   TIMESTAMPTZ,
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT tickets_status_check
        CHECK (status IN ('registered', 'attended', 'cancelled')),
    CONSTRAINT tickets_secret_unique UNIQUE (ticket_secret),
    CONSTRAINT tickets_attended_check CHECK (
        status <> 'attended' OR scanned_at IS NOT NULL
    ),
    CONSTRAINT tickets_cancelled_check CHECK (
        status <> 'cancelled' OR cancelled_at IS NOT NULL
    )
);

-- a user can hold only ONE non-cancelled ticket per event
CREATE UNIQUE INDEX uq_tickets_active_per_user_event
    ON tickets (event_id, user_id) WHERE status <> 'cancelled';

CREATE INDEX idx_tickets_user_status  ON tickets (user_id, status);
CREATE INDEX idx_tickets_event_status ON tickets (event_id, status);

CREATE TRIGGER trg_tickets_updated_at
    BEFORE UPDATE ON tickets
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 6. payments  (SIMULATED - no real payment gateway, per project scope)
--    One payment per ticket for paid events.
-- ---------------------------------------------------------------------
CREATE TABLE payments (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    ticket_id   UUID        NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    user_id     UUID        NOT NULL REFERENCES users(id)   ON DELETE CASCADE,
    amount      INTEGER     NOT NULL,                  -- KRW
    method      TEXT        NOT NULL DEFAULT 'simulated_card',
    status      TEXT        NOT NULL DEFAULT 'pending',
    paid_at     TIMESTAMPTZ,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT payments_ticket_unique UNIQUE (ticket_id),
    CONSTRAINT payments_amount_check  CHECK (amount > 0),
    CONSTRAINT payments_method_check
        CHECK (method IN ('simulated_card', 'simulated_kakaopay', 'simulated_naverpay')),
    CONSTRAINT payments_status_check
        CHECK (status IN ('pending', 'success', 'failed', 'refunded')),
    CONSTRAINT payments_paid_at_check CHECK (
        status NOT IN ('success', 'refunded') OR paid_at IS NOT NULL
    )
);

CREATE INDEX idx_payments_user_id ON payments (user_id);

CREATE TRIGGER trg_payments_updated_at
    BEFORE UPDATE ON payments
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 7. ticket_scans
--    Raw log of every scan done by a ticketing device (offline first,
--    synced to the server later). Lets the backend resolve conflicts when
--    two offline scanners accept the same ticket: the EARLIEST accepted
--    scan wins, the later one is marked 'duplicate' during sync.
--
--    client_scan_id is generated on the device (UUID) so re-sending the
--    same batch after a network failure does not create duplicate rows.
-- ---------------------------------------------------------------------
CREATE TABLE ticket_scans (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_scan_id   UUID        NOT NULL,
    ticket_id        UUID        REFERENCES tickets(id) ON DELETE CASCADE, -- NULL if QR was invalid/unknown
    event_id         UUID        NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    scanner_user_id  UUID        NOT NULL REFERENCES users(id)  ON DELETE CASCADE,
    device_id        TEXT        NOT NULL,
    result           TEXT        NOT NULL,
    scanned_at       TIMESTAMPTZ NOT NULL,   -- time on the scanner device
    synced_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT ticket_scans_client_scan_id_unique UNIQUE (client_scan_id),
    CONSTRAINT ticket_scans_result_check CHECK (
        result IN ('accepted', 'duplicate', 'already_used', 'invalid', 'expired')
    )
);

CREATE INDEX idx_ticket_scans_event_id  ON ticket_scans (event_id, scanned_at);
CREATE INDEX idx_ticket_scans_ticket_id ON ticket_scans (ticket_id);


-- ---------------------------------------------------------------------
-- 8. device_tokens
--    Firebase Cloud Messaging tokens. A user can have several devices.
-- ---------------------------------------------------------------------
CREATE TABLE device_tokens (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     UUID        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    fcm_token   TEXT        NOT NULL,
    platform    TEXT        NOT NULL DEFAULT 'android',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT device_tokens_fcm_token_unique UNIQUE (fcm_token),
    CONSTRAINT device_tokens_platform_check   CHECK (platform IN ('android'))
);

CREATE INDEX idx_device_tokens_user_id ON device_tokens (user_id);

CREATE TRIGGER trg_device_tokens_updated_at
    BEFORE UPDATE ON device_tokens
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();


-- ---------------------------------------------------------------------
-- 9. notifications
--    In-app notification inbox (the "Notifications" tab). A row is written
--    for every push sent, so the user can still read it later.
-- ---------------------------------------------------------------------
CREATE TABLE notifications (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     UUID        NOT NULL REFERENCES users(id)  ON DELETE CASCADE,
    event_id    UUID        REFERENCES events(id) ON DELETE CASCADE,
    type        TEXT        NOT NULL,
    title       TEXT        NOT NULL,
    body        TEXT        NOT NULL,
    is_read     BOOLEAN     NOT NULL DEFAULT FALSE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT notifications_type_check CHECK (
        type IN ('event_cancelled', 'event_updated', 'weather_alert',
                 'booking_confirmed', 'general')
    )
);

CREATE INDEX idx_notifications_user_unread
    ON notifications (user_id, is_read, created_at DESC);
