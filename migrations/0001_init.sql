-- WesClass backend — initial schema
-- PostgreSQL 16+ (gen_random_uuid is built in since PostgreSQL 13).

CREATE TYPE user_role AS ENUM ('user', 'organizer', 'handler', 'admin');
CREATE TYPE event_status AS ENUM ('draft', 'published', 'cancelled', 'completed');
CREATE TYPE booking_status AS ENUM ('confirmed', 'cancelled', 'checked_in');
CREATE TYPE ticket_status AS ENUM ('active', 'checked_in', 'cancelled', 'revoked');
CREATE TYPE scan_result AS ENUM ('accepted', 'duplicate', 'rejected', 'invalid');
CREATE TYPE notification_kind AS ENUM (
    'booking_confirmed',
    'booking_cancelled',
    'event_cancelled',
    'event_updated',
    'weather_alert',
    'system'
);
CREATE TYPE push_status AS ENUM ('pending', 'sent', 'failed', 'skipped');
CREATE TYPE risk_level AS ENUM ('low', 'moderate', 'high', 'unknown');

-- ---------------------------------------------------------------------------
-- Shared trigger: keep updated_at accurate even for manual SQL fixes.
-- ---------------------------------------------------------------------------
CREATE FUNCTION set_updated_at() RETURNS trigger AS $$
BEGIN
    NEW.updated_at = now();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- Identity
-- ---------------------------------------------------------------------------
CREATE TABLE users (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    firebase_uid TEXT UNIQUE,
    email TEXT NOT NULL UNIQUE CHECK (email = lower(email)),
    display_name TEXT NOT NULL,
    photo_url TEXT,
    role user_role NOT NULL DEFAULT 'user',
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER users_set_updated_at
    BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE organizer_profiles (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    organization_name TEXT NOT NULL,
    contact_email TEXT,
    description TEXT,
    verified BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER organizer_profiles_set_updated_at
    BEFORE UPDATE ON organizer_profiles
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---------------------------------------------------------------------------
-- Events
-- ---------------------------------------------------------------------------
CREATE TABLE events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    external_source TEXT NOT NULL DEFAULT 'organizer',
    external_id TEXT,
    organizer_id UUID REFERENCES users(id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT 'other',
    venue_name TEXT NOT NULL DEFAULT '',
    address TEXT NOT NULL DEFAULT '',
    district TEXT,
    latitude DOUBLE PRECISION,
    longitude DOUBLE PRECISION,
    starts_at TIMESTAMPTZ NOT NULL,
    ends_at TIMESTAMPTZ,
    is_free BOOLEAN NOT NULL DEFAULT TRUE,
    price_krw INTEGER NOT NULL DEFAULT 0 CHECK (price_krw >= 0),
    capacity INTEGER CHECK (capacity IS NULL OR capacity > 0),
    image_url TEXT,
    source_url TEXT,
    status event_status NOT NULL DEFAULT 'draft',
    cancellation_reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT events_external_unique UNIQUE (external_source, external_id),
    CONSTRAINT events_time_order CHECK (ends_at IS NULL OR ends_at > starts_at),
    CONSTRAINT events_coordinates CHECK (
        (latitude IS NULL AND longitude IS NULL)
        OR (latitude BETWEEN -90 AND 90 AND longitude BETWEEN -180 AND 180)
    )
);

CREATE INDEX events_discovery_idx ON events (starts_at) WHERE status = 'published';
CREATE INDEX events_status_idx ON events (status, starts_at DESC);
CREATE INDEX events_district_idx ON events (district) WHERE status = 'published';
CREATE INDEX events_category_idx ON events (category) WHERE status = 'published';
CREATE INDEX events_organizer_idx ON events (organizer_id, created_at DESC);

CREATE TRIGGER events_set_updated_at
    BEFORE UPDATE ON events
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---------------------------------------------------------------------------
-- Bookings, tickets, scans
-- ---------------------------------------------------------------------------
CREATE TABLE bookings (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status booking_status NOT NULL DEFAULT 'confirmed',
    payment_status TEXT NOT NULL DEFAULT 'not_required',
    payment_ref TEXT,
    booked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    cancelled_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT bookings_payment_status CHECK (
        payment_status IN ('not_required', 'simulated_paid', 'simulated_refunded')
    )
);

-- One active booking per user/event; cancelled bookings may be re-booked.
CREATE UNIQUE INDEX bookings_one_active_per_user_event
    ON bookings (event_id, user_id)
    WHERE status <> 'cancelled';

CREATE INDEX bookings_user_idx ON bookings (user_id, booked_at DESC);
CREATE INDEX bookings_event_idx ON bookings (event_id, status);

CREATE TRIGGER bookings_set_updated_at
    BEFORE UPDATE ON bookings
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE tickets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    booking_id UUID NOT NULL UNIQUE REFERENCES bookings(id) ON DELETE CASCADE,
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status ticket_status NOT NULL DEFAULT 'active',
    checked_in_at TIMESTAMPTZ,
    checked_in_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX tickets_event_idx ON tickets (event_id, status);
CREATE INDEX tickets_user_idx ON tickets (user_id, created_at DESC);
CREATE INDEX tickets_booking_idx ON tickets (booking_id);

CREATE TRIGGER tickets_set_updated_at
    BEFORE UPDATE ON tickets
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE gate_assignments (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    handler_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    gate_id TEXT NOT NULL DEFAULT 'gate-1',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT gate_assignments_unique UNIQUE (event_id, handler_id, gate_id)
);

CREATE INDEX gate_assignments_handler_idx ON gate_assignments (handler_id, event_id);

CREATE TABLE scans (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_scan_id TEXT NOT NULL UNIQUE,
    ticket_id UUID REFERENCES tickets(id) ON DELETE SET NULL,
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    handler_id UUID REFERENCES users(id) ON DELETE SET NULL,
    gate_id TEXT NOT NULL DEFAULT '',
    device_id TEXT,
    scanned_at TIMESTAMPTZ NOT NULL,
    synced_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    result scan_result NOT NULL,
    reason TEXT,
    offline BOOLEAN NOT NULL DEFAULT FALSE,
    qr_hash TEXT
);

CREATE INDEX scans_event_idx ON scans (event_id, scanned_at DESC);
CREATE INDEX scans_ticket_idx ON scans (ticket_id);

-- ---------------------------------------------------------------------------
-- Weather
-- ---------------------------------------------------------------------------
CREATE TABLE weather_snapshots (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id UUID NOT NULL UNIQUE REFERENCES events(id) ON DELETE CASCADE,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    forecast_for TIMESTAMPTZ NOT NULL,
    temperature_c DOUBLE PRECISION,
    apparent_temperature_c DOUBLE PRECISION,
    precipitation_probability INTEGER,
    precipitation_mm DOUBLE PRECISION,
    weather_code INTEGER,
    wind_speed_kmh DOUBLE PRECISION,
    risk risk_level NOT NULL DEFAULT 'unknown',
    summary TEXT NOT NULL DEFAULT '',
    hourly JSONB NOT NULL DEFAULT '[]'::jsonb
);

CREATE INDEX weather_fetched_idx ON weather_snapshots (fetched_at);

-- ---------------------------------------------------------------------------
-- Notifications and devices
-- ---------------------------------------------------------------------------
CREATE TABLE notifications (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    event_id UUID REFERENCES events(id) ON DELETE CASCADE,
    kind notification_kind NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    data JSONB NOT NULL DEFAULT '{}'::jsonb,
    read_at TIMESTAMPTZ,
    push_status push_status NOT NULL DEFAULT 'pending',
    push_attempts INTEGER NOT NULL DEFAULT 0,
    push_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX notifications_user_idx ON notifications (user_id, created_at DESC);
CREATE INDEX notifications_pending_idx ON notifications (created_at)
    WHERE push_status = 'pending';

CREATE TABLE push_tokens (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token TEXT NOT NULL UNIQUE,
    platform TEXT NOT NULL DEFAULT 'android',
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX push_tokens_user_idx ON push_tokens (user_id) WHERE is_active;

CREATE TRIGGER push_tokens_set_updated_at
    BEFORE UPDATE ON push_tokens
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---------------------------------------------------------------------------
-- Operations
-- ---------------------------------------------------------------------------
CREATE TABLE sync_runs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    source TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'success', 'failed', 'skipped')),
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    items_seen INTEGER NOT NULL DEFAULT 0,
    items_upserted INTEGER NOT NULL DEFAULT 0,
    items_skipped INTEGER NOT NULL DEFAULT 0,
    error TEXT
);

CREATE INDEX sync_runs_source_idx ON sync_runs (source, started_at DESC);
