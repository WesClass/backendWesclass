-- =====================================================================
-- SeoRoute - backend operations table
--
-- The product schema is owned by the Database Engineer (SeoRouteDB).
-- This migration only adds an internal audit table used by the backend
-- to expose ingestion health through /api/v1/admin/sync-runs. It does
-- not alter any product table.
-- =====================================================================

CREATE TABLE sync_runs (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    source         TEXT NOT NULL,
    status         TEXT NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'success', 'failed', 'skipped')),
    started_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at    TIMESTAMPTZ,
    items_seen     INTEGER NOT NULL DEFAULT 0,
    items_upserted INTEGER NOT NULL DEFAULT 0,
    items_skipped  INTEGER NOT NULL DEFAULT 0,
    error          TEXT
);

CREATE INDEX idx_sync_runs_source_started
    ON sync_runs (source, started_at DESC);
