-- =====================================================================
-- SeoRoute - Database rule tests
-- Run AFTER migrations + seed_dev.sql:
--   psql -h localhost -U seoroute -d seoroute -f tests/test_rules.sql
-- Everything runs inside one transaction and is ROLLED BACK at the end,
-- so the database is left unchanged. Any failure stops the script.
-- =====================================================================
\set ON_ERROR_STOP on
\set QUIET on
BEGIN;

-- Seed ids used below
--   attendee1 10000000-...-04   attendee2 10000000-...-05
--   event free_open   20000000-...-01
--   event free_booking (100 seats, attendee1 has a ticket) 20000000-...-02
--   event paid (50 seats, attendee2 has a paid ticket)     20000000-...-03
--   ticket of attendee2 on paid event 30000000-...-02

-- ---------------------------------------------------------------------
-- A. Constraints reject invalid data
-- ---------------------------------------------------------------------
DO $$
BEGIN
  BEGIN
    UPDATE events SET remaining_capacity = -1 WHERE id = '20000000-0000-0000-0000-000000000002';
    RAISE EXCEPTION 'FAIL A1: negative remaining_capacity accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A1: remaining_capacity cannot go below 0';
  END;

  BEGIN
    UPDATE events SET remaining_capacity = 101 WHERE id = '20000000-0000-0000-0000-000000000002';
    RAISE EXCEPTION 'FAIL A2: remaining_capacity > capacity accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A2: remaining_capacity cannot exceed capacity';
  END;

  BEGIN
    UPDATE events SET price = 0 WHERE id = '20000000-0000-0000-0000-000000000003';
    RAISE EXCEPTION 'FAIL A3: paid event with price 0 accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A3: paid event must have price > 0';
  END;

  BEGIN
    UPDATE events SET end_time = start_time - INTERVAL '1 hour' WHERE id = '20000000-0000-0000-0000-000000000001';
    RAISE EXCEPTION 'FAIL A4: end_time before start_time accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A4: end_time must be >= start_time';
  END;

  BEGIN
    UPDATE events SET capacity = 10, remaining_capacity = 10 WHERE id = '20000000-0000-0000-0000-000000000001';
    RAISE EXCEPTION 'FAIL A5: free_open event with capacity accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A5: free_open event has no quota';
  END;

  BEGIN
    INSERT INTO users (firebase_uid, email, name, role) VALUES ('t-uid', 't@example.com', 'T', 'ticketing');
    RAISE EXCEPTION 'FAIL A6: ticketing user without organizer accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A6: ticketing/organizer account must belong to an organizer';
  END;

  BEGIN
    INSERT INTO users (firebase_uid, email, name, role) VALUES ('x-uid', 'x@example.com', 'X', 'superuser');
    RAISE EXCEPTION 'FAIL A7: unknown role accepted';
  EXCEPTION WHEN check_violation THEN RAISE NOTICE 'PASS A7: only known roles allowed';
  END;

  BEGIN
    INSERT INTO tickets (event_id, user_id, ticket_secret)
    VALUES ('20000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000004', 'dup-test-secret');
    RAISE EXCEPTION 'FAIL A8: second active ticket for same user/event accepted';
  EXCEPTION WHEN unique_violation THEN RAISE NOTICE 'PASS A8: one active ticket per user per event';
  END;

  BEGIN
    INSERT INTO event_interests (user_id, event_id)
    VALUES ('10000000-0000-0000-0000-000000000004', '20000000-0000-0000-0000-000000000001');
    RAISE EXCEPTION 'FAIL A9: duplicate interest accepted';
  EXCEPTION WHEN unique_violation THEN RAISE NOTICE 'PASS A9: a user can be interested in an event only once';
  END;
END $$;

-- ---------------------------------------------------------------------
-- B. Reference queries, prepared WITHOUT declared types
--    (same type inference the Rust driver gets)
-- ---------------------------------------------------------------------
PREPARE book_seat AS
  UPDATE events SET remaining_capacity = remaining_capacity - 1
  WHERE id = $1 AND access_type IN ('free_booking', 'paid')
    AND status = 'published' AND remaining_capacity > 0
  RETURNING id;

PREPARE add_interest AS
  INSERT INTO event_interests (user_id, event_id)
  SELECT $1::uuid, e.id FROM events e
  WHERE e.id = $2 AND e.access_type = 'free_open' AND e.status = 'published'
  ON CONFLICT DO NOTHING;

PREPARE cancel_ticket AS
  WITH cancelled AS (
      UPDATE tickets SET status = 'cancelled', cancelled_at = NOW()
      WHERE id = $1 AND user_id = $2 AND status = 'registered'
      RETURNING id, event_id
  ),
  seat AS (
      UPDATE events e SET remaining_capacity = e.remaining_capacity + 1
      FROM cancelled c WHERE e.id = c.event_id
  )
  UPDATE payments p SET status = 'refunded'
  FROM cancelled c WHERE p.ticket_id = c.id AND p.status = 'success';

PREPARE save_weather AS
  UPDATE events
  SET rain_probability   = $2::smallint,
      precipitation_mm   = $3::numeric,
      rain_risk          = (COALESCE($2::smallint, 0) >= 70 OR COALESCE($3::numeric, 0) > 5),
      weather_checked_at = NOW()
  WHERE id = $1;

-- B1. booking takes one seat
EXECUTE book_seat('20000000-0000-0000-0000-000000000002');
DO $$ BEGIN
  IF (SELECT remaining_capacity FROM events WHERE id = '20000000-0000-0000-0000-000000000002') <> 98 THEN
    RAISE EXCEPTION 'FAIL B1: seat not taken';
  END IF;
  RAISE NOTICE 'PASS B1: booking decrements remaining_capacity (99 -> 98)';
END $$;

-- B2. quota full -> booking returns no row
UPDATE events SET remaining_capacity = 0 WHERE id = '20000000-0000-0000-0000-000000000002';
CREATE TEMP TABLE b2 AS
  WITH r AS (
    UPDATE events SET remaining_capacity = remaining_capacity - 1
    WHERE id = '20000000-0000-0000-0000-000000000002'
      AND access_type IN ('free_booking', 'paid') AND status = 'published'
      AND remaining_capacity > 0
    RETURNING id)
  SELECT count(*) AS n FROM r;
DO $$ BEGIN
  IF (SELECT n FROM b2) <> 0 THEN RAISE EXCEPTION 'FAIL B2: booked a full event'; END IF;
  RAISE NOTICE 'PASS B2: full event cannot be booked ("Kuota Penuh")';
END $$;

-- B3. free_open event cannot be "booked"
CREATE TEMP TABLE b3 AS
  WITH r AS (
    UPDATE events SET remaining_capacity = remaining_capacity - 1
    WHERE id = '20000000-0000-0000-0000-000000000001'
      AND access_type IN ('free_booking', 'paid') AND status = 'published'
      AND remaining_capacity > 0
    RETURNING id)
  SELECT count(*) AS n FROM r;
DO $$ BEGIN
  IF (SELECT n FROM b3) <> 0 THEN RAISE EXCEPTION 'FAIL B3: booked a free_open event'; END IF;
  RAISE NOTICE 'PASS B3: free_open event is not bookable';
END $$;

-- B4. interest with untyped parameter works
EXECUTE add_interest('10000000-0000-0000-0000-000000000005', '20000000-0000-0000-0000-000000000004');
DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM event_interests
                 WHERE user_id = '10000000-0000-0000-0000-000000000005'
                   AND event_id = '20000000-0000-0000-0000-000000000004') THEN
    RAISE EXCEPTION 'FAIL B4: interest not saved';
  END IF;
  RAISE NOTICE 'PASS B4: "Interested" saved';
END $$;

-- B5. cancel by WRONG user does nothing
EXECUTE cancel_ticket('30000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000004');
DO $$ BEGIN
  IF (SELECT status FROM tickets  WHERE id = '30000000-0000-0000-0000-000000000002') <> 'registered'
  OR (SELECT status FROM payments WHERE ticket_id = '30000000-0000-0000-0000-000000000002') <> 'success'
  OR (SELECT remaining_capacity FROM events WHERE id = '20000000-0000-0000-0000-000000000003') <> 49 THEN
    RAISE EXCEPTION 'FAIL B5: another user could cancel/refund the ticket';
  END IF;
  RAISE NOTICE 'PASS B5: another user cannot cancel the ticket (no refund, no seat change)';
END $$;

-- B6. cancel by owner: ticket cancelled + seat returned + payment refunded
EXECUTE cancel_ticket('30000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000005');
DO $$ BEGIN
  IF (SELECT status FROM tickets  WHERE id = '30000000-0000-0000-0000-000000000002') <> 'cancelled' THEN
    RAISE EXCEPTION 'FAIL B6: ticket not cancelled'; END IF;
  IF (SELECT remaining_capacity FROM events WHERE id = '20000000-0000-0000-0000-000000000003') <> 50 THEN
    RAISE EXCEPTION 'FAIL B6: seat not returned'; END IF;
  IF (SELECT status FROM payments WHERE ticket_id = '30000000-0000-0000-0000-000000000002') <> 'refunded' THEN
    RAISE EXCEPTION 'FAIL B6: payment not refunded'; END IF;
  RAISE NOTICE 'PASS B6: owner cancel -> ticket cancelled, seat returned (49 -> 50), payment refunded';
END $$;

-- B7. cancelling the same ticket twice does not return a second seat
EXECUTE cancel_ticket('30000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000005');
DO $$ BEGIN
  IF (SELECT remaining_capacity FROM events WHERE id = '20000000-0000-0000-0000-000000000003') <> 50 THEN
    RAISE EXCEPTION 'FAIL B7: double cancel returned a second seat'; END IF;
  RAISE NOTICE 'PASS B7: double cancel is harmless';
END $$;

-- B8. user can book again after cancelling
INSERT INTO tickets (event_id, user_id, ticket_secret)
VALUES ('20000000-0000-0000-0000-000000000003', '10000000-0000-0000-0000-000000000005', 'rebook-test-secret');
DO $$ BEGIN RAISE NOTICE 'PASS B8: user can re-book after cancelling'; END $$;

-- B9. weather save, including NULL precipitation
EXECUTE save_weather('20000000-0000-0000-0000-000000000002', 80, NULL);
EXECUTE save_weather('20000000-0000-0000-0000-000000000001', 20, 1.5);
DO $$ BEGIN
  IF NOT (SELECT rain_risk FROM events WHERE id = '20000000-0000-0000-0000-000000000002') THEN
    RAISE EXCEPTION 'FAIL B9: 80%% rain not flagged'; END IF;
  IF (SELECT rain_risk FROM events WHERE id = '20000000-0000-0000-0000-000000000001') THEN
    RAISE EXCEPTION 'FAIL B9: 20%% rain flagged'; END IF;
  RAISE NOTICE 'PASS B9: weather rain_risk computed (80%% -> risk, 20%% -> safe, NULL handled)';
END $$;

-- B10. Seoul API sync is idempotent (UPSERT twice -> still one row)
INSERT INTO events (organizer_id, source, external_id, title, category, start_time, end_time,
                    venue_name, access_type)
VALUES ('00000000-0000-0000-0000-000000000001', 'seoul_api', 'demo-seoul-0001', 'Renamed by sync',
        'Exhibition', NOW(), NOW() + INTERVAL '1 day', 'Seoul Museum of Art', 'free_open')
ON CONFLICT (source, external_id) WHERE external_id IS NOT NULL
DO UPDATE SET title = EXCLUDED.title;
DO $$ BEGIN
  IF (SELECT count(*) FROM events WHERE external_id = 'demo-seoul-0001') <> 1
  OR (SELECT title FROM events WHERE external_id = 'demo-seoul-0001') <> 'Renamed by sync' THEN
    RAISE EXCEPTION 'FAIL B10: sync duplicated or did not update'; END IF;
  RAISE NOTICE 'PASS B10: Seoul API sync updates instead of duplicating';
END $$;

DO $$ BEGIN RAISE NOTICE '=== ALL TESTS PASSED (changes rolled back) ==='; END $$;
ROLLBACK;
