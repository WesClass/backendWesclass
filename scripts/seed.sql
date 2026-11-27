-- =====================================================================
-- SeoRoute - Development / demo seed data
-- Run AFTER the migrations. Safe to re-run: it wipes the tables first.
--
-- NOTE: firebase_uid values below are placeholders ("dev-..."). For a real
-- login, create the account in Firebase Auth first, then replace the
-- placeholder with the real Firebase UID.
-- Event times are relative to NOW() so the demo data is always "upcoming".
-- =====================================================================

BEGIN;

TRUNCATE notifications, device_tokens, ticket_scans, payments, tickets,
         event_interests, events, users, organizers
RESTART IDENTITY CASCADE;

-- ---------------------------------------------------------------------
-- Organizers
-- ---------------------------------------------------------------------
INSERT INTO organizers (id, name, certification_number, support_email, support_phone, is_system) VALUES
  ('00000000-0000-0000-0000-000000000001', 'Seoul Metropolitan Government', NULL,
   'opendata@seoul.go.kr', '120', TRUE),                       -- owns Seoul API events
  ('00000000-0000-0000-0000-000000000002', 'Hangang Live Productions', '123-45-67890',
   'support@hanganglive.example', '02-1234-5678', FALSE);

-- ---------------------------------------------------------------------
-- Users (one per role + 2 attendees)
-- ---------------------------------------------------------------------
INSERT INTO users (id, firebase_uid, email, name, role, organizer_id) VALUES
  ('10000000-0000-0000-0000-000000000001', 'dev-admin-uid',     'admin@seoroute.example',     'App Admin',        'admin',     NULL),
  ('10000000-0000-0000-0000-000000000002', 'dev-organizer-uid', 'organizer@hanganglive.example','Hangang Live EO', 'organizer', '00000000-0000-0000-0000-000000000002'),
  ('10000000-0000-0000-0000-000000000003', 'dev-ticketing-uid', 'gate1@hanganglive.example',  'Gate Staff 1',     'ticketing', '00000000-0000-0000-0000-000000000002'),
  ('10000000-0000-0000-0000-000000000004', 'dev-attendee1-uid', 'attendee1@example.com',      'Kim Minji',        'attendee',  NULL),
  ('10000000-0000-0000-0000-000000000005', 'dev-attendee2-uid', 'attendee2@example.com',      'Budi Santoso',     'attendee',  NULL);

-- ---------------------------------------------------------------------
-- Events
-- ---------------------------------------------------------------------
INSERT INTO events (
  id, organizer_id, created_by, source, external_id,
  title, description, category, start_time, end_time,
  venue_name, district, latitude, longitude, is_outdoor,
  access_type, price, capacity, remaining_capacity,
  poster_url, status, rain_risk, rain_probability
) VALUES
  -- 1. free_open, outdoor, manual
  ('20000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000002',
   'manual', NULL,
   'Hangang Moonlight Market', 'Night market with food trucks and live acoustic music by the river.', 'Festival',
   date_trunc('day', NOW()) + INTERVAL '2 days 18 hours', date_trunc('day', NOW()) + INTERVAL '2 days 22 hours',
   'Yeouido Hangang Park', 'Yeongdeungpo-gu', 37.5284, 126.9327, TRUE,
   'free_open', 0, NULL, NULL,
   NULL, 'published', TRUE, 70),

  -- 2. free_booking, outdoor, manual (has quota)
  ('20000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000002',
   'manual', NULL,
   'Banpo Bridge Rainbow Fountain Night Run', 'Free 5K fun run. Booking required, limited slots.', 'Sports',
   date_trunc('day', NOW()) + INTERVAL '5 days 19 hours', date_trunc('day', NOW()) + INTERVAL '5 days 21 hours',
   'Banpo Hangang Park', 'Seocho-gu', 37.5110, 126.9960, TRUE,
   'free_booking', 0, 100, 99,
   NULL, 'published', FALSE, 10),

  -- 3. paid, indoor, manual
  ('20000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000002',
   'manual', NULL,
   'Indie Band Night at Hongdae', 'Three indie bands, one night.', 'Concert',
   date_trunc('day', NOW()) + INTERVAL '7 days 19 hours', date_trunc('day', NOW()) + INTERVAL '7 days 22 hours',
   'Hongdae Rolling Hall', 'Mapo-gu', 37.5509, 126.9227, FALSE,
   'paid', 25000, 50, 49,
   NULL, 'published', FALSE, NULL),

  -- 4. imported from Seoul Open Data Plaza (multi-day exhibition)
  ('20000000-0000-0000-0000-000000000004', '00000000-0000-0000-0000-000000000001', NULL,
   'seoul_api', 'demo-seoul-0001',
   'Seoul Museum of Art Special Exhibition', 'Imported sample record from culturalEventInfo.', 'Exhibition',
   date_trunc('day', NOW()) - INTERVAL '3 days', date_trunc('day', NOW()) + INTERVAL '30 days',
   'Seoul Museum of Art', 'Jung-gu', 37.5640, 126.9738, FALSE,
   'free_open', 0, NULL, NULL,
   NULL, 'published', FALSE, NULL),

  -- 5. cancelled event (to test the cancellation notification UI)
  ('20000000-0000-0000-0000-000000000005', '00000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000002',
   'manual', NULL,
   'Ttukseom Picnic Concert', 'Cancelled due to heavy rain forecast.', 'Concert',
   date_trunc('day', NOW()) + INTERVAL '3 days 17 hours', date_trunc('day', NOW()) + INTERVAL '3 days 20 hours',
   'Ttukseom Hangang Park', 'Gwangjin-gu', 37.5299, 127.0670, TRUE,
   'free_booking', 0, 200, 200,
   NULL, 'cancelled', TRUE, 85);

-- ---------------------------------------------------------------------
-- Interests (free_open)
-- ---------------------------------------------------------------------
INSERT INTO event_interests (user_id, event_id) VALUES
  ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000001'),
  ('10000000-0000-0000-0000-000000000005', '20000000-0000-0000-0000-000000000001'),
  ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000004');

-- ---------------------------------------------------------------------
-- Tickets (remaining_capacity above already reflects these)
-- ---------------------------------------------------------------------
INSERT INTO tickets (id, event_id, user_id, ticket_secret, status, cancelled_at) VALUES
  ('30000000-0000-0000-0000-000000000001', '20000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000004',
   'a3f1c2d4e5b60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90', 'registered', NULL),
  ('30000000-0000-0000-0000-000000000002', '20000000-0000-0000-0000-000000000003', '10000000-0000-0000-0000-000000000005',
   'b4e2d3c5f6a70819304b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1', 'registered', NULL),
  ('30000000-0000-0000-0000-000000000003', '20000000-0000-0000-0000-000000000005', '10000000-0000-0000-0000-000000000004',
   'c5f3e4d6a7b8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192', 'cancelled', NOW());

INSERT INTO payments (ticket_id, user_id, amount, method, status, paid_at) VALUES
  ('30000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000005', 25000, 'simulated_card', 'success', NOW());

-- ---------------------------------------------------------------------
-- Notifications
-- ---------------------------------------------------------------------
INSERT INTO notifications (user_id, event_id, type, title, body) VALUES
  ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000005', 'event_cancelled',
   'Event cancelled', 'Ttukseom Picnic Concert has been cancelled by the organizer.'),
  ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000001', 'weather_alert',
   'Rain warning', 'High rain risk (70%) at Yeouido Hangang Park. Bring an umbrella!'),
  ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000002', 'booking_confirmed',
   'Booking confirmed', 'Your ticket for Banpo Bridge Rainbow Fountain Night Run is ready.');

COMMIT;
