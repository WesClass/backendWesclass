-- =====================================================================
-- SeoRoute - uploaded event cover images
--
-- Organizers upload a cover photo from the app. The bytes live here, in
-- their own table, so event queries (e.*) never load image data. The
-- matching events.poster_url points at GET /api/v1/events/{id}/poster.
-- =====================================================================

CREATE TABLE event_posters (
    event_id     UUID PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    content_type TEXT NOT NULL,
    data         BYTEA NOT NULL,
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
