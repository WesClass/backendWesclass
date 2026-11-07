-- Demo data for local development and the end-to-end smoke test.
-- Safe to run multiple times. Start the API once so migrations are applied:
--   psql "$DATABASE_URL" -f scripts/seed.sql

INSERT INTO users (id, email, display_name, role) VALUES
    ('11111111-1111-4111-8111-111111111111', 'organizer@wesclass.dev', 'WesClass Events', 'organizer'),
    ('22222222-2222-4222-8222-222222222222', 'user@wesclass.dev', 'Demo Visitor', 'user'),
    ('33333333-3333-4333-8333-333333333333', 'handler@wesclass.dev', 'Demo Gate Handler', 'handler'),
    ('44444444-4444-4444-8444-444444444444', 'admin@wesclass.dev', 'Demo Admin', 'admin')
ON CONFLICT (email) DO UPDATE SET
    display_name = EXCLUDED.display_name,
    role = EXCLUDED.role;

INSERT INTO organizer_profiles (user_id, organization_name, contact_email, description, verified)
VALUES (
    (SELECT id FROM users WHERE email = 'organizer@wesclass.dev'),
    'WesClass Events',
    'organizer@wesclass.dev',
    'Demo organizer account for the WesClass mobile project.',
    TRUE
)
ON CONFLICT (user_id) DO NOTHING;

INSERT INTO events (
    id, external_source, external_id, organizer_id, title, description, category,
    venue_name, address, district, latitude, longitude, starts_at, ends_at,
    is_free, price_krw, capacity, image_url, status
) VALUES
    (
        'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1',
        'seed', 'seed-seoul-jazz-night',
        (SELECT id FROM users WHERE email = 'organizer@wesclass.dev'),
        'Seoul Jazz Night',
        'An open-air evening of Seoul jazz musicians at Seoul Plaza. Bring a mat and enjoy the city lights.',
        'Music',
        'Seoul Plaza', 'Seoul Plaza, Jung-gu, Seoul', 'Jung-gu',
        37.5663, 126.9779,
        date_trunc('hour', now()) + interval '2 hours',
        date_trunc('hour', now()) + interval '4 hours 30 minutes',
        TRUE, 0, 200,
        'https://images.unsplash.com/photo-1516280440614-37939bbacd81?w=1200',
        'published'
    ),
    (
        'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2',
        'seed', 'seed-han-river-light-festival',
        (SELECT id FROM users WHERE email = 'organizer@wesclass.dev'),
        'Han River Light Festival',
        'Light installations and food trucks along the Han River. A family-friendly evening walk.',
        'Festival',
        'Yeouido Hangang Park', '330 Yeouidong-ro, Yeongdeungpo-gu, Seoul', 'Yeongdeungpo-gu',
        37.5285, 126.9340,
        (date_trunc('day', now() AT TIME ZONE 'Asia/Seoul') + interval '4 days 18 hours 30 minutes') AT TIME ZONE 'Asia/Seoul',
        (date_trunc('day', now() AT TIME ZONE 'Asia/Seoul') + interval '4 days 22 hours') AT TIME ZONE 'Asia/Seoul',
        TRUE, 0, 500,
        'https://images.unsplash.com/photo-1519501025264-65ba15a82390?w=1200',
        'published'
    ),
    (
        'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3',
        'seed', 'seed-kpop-dance-workshop',
        (SELECT id FROM users WHERE email = 'organizer@wesclass.dev'),
        'K-Pop Dance Workshop',
        'Learn a short K-pop choreography with professional instructors. No experience required.',
        'Workshop',
        'COEX Convention Center', '513 Yeongdong-daero, Gangnam-gu, Seoul', 'Gangnam-gu',
        37.5115, 127.0595,
        (date_trunc('day', now() AT TIME ZONE 'Asia/Seoul') + interval '6 days 14 hours') AT TIME ZONE 'Asia/Seoul',
        (date_trunc('day', now() AT TIME ZONE 'Asia/Seoul') + interval '6 days 17 hours') AT TIME ZONE 'Asia/Seoul',
        FALSE, 15000, 80,
        'https://images.unsplash.com/photo-1547153760-18fc86324498?w=1200',
        'published'
    )
ON CONFLICT (external_source, external_id) DO UPDATE SET
    organizer_id = EXCLUDED.organizer_id,
    title = EXCLUDED.title,
    description = EXCLUDED.description,
    category = EXCLUDED.category,
    venue_name = EXCLUDED.venue_name,
    address = EXCLUDED.address,
    district = EXCLUDED.district,
    latitude = EXCLUDED.latitude,
    longitude = EXCLUDED.longitude,
    starts_at = EXCLUDED.starts_at,
    ends_at = EXCLUDED.ends_at,
    is_free = EXCLUDED.is_free,
    price_krw = EXCLUDED.price_krw,
    capacity = EXCLUDED.capacity,
    image_url = EXCLUDED.image_url,
    status = EXCLUDED.status,
    updated_at = now();

INSERT INTO weather_snapshots (
    event_id, forecast_for, temperature_c, apparent_temperature_c,
    precipitation_probability, precipitation_mm, weather_code, wind_speed_kmh,
    risk, summary, hourly
)
VALUES (
    'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1',
    date_trunc('hour', now()) + interval '2 hours',
    14.0, 13.0, 20, 0.0, 1, 7.0, 'low',
    'Clear skies expected around the event (20% precipitation chance). Around 14°C.',
    '[]'::jsonb
)
ON CONFLICT (event_id) DO UPDATE SET
    forecast_for = EXCLUDED.forecast_for,
    fetched_at = now();

INSERT INTO gate_assignments (event_id, handler_id, gate_id)
VALUES (
    'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1',
    (SELECT id FROM users WHERE email = 'handler@wesclass.dev'),
    'gate-A'
)
ON CONFLICT (event_id, handler_id, gate_id) DO NOTHING;
