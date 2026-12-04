CREATE TABLE IF NOT EXISTS dnssec_parent_observations (
    zone_id UUID PRIMARY KEY REFERENCES zones(id) ON DELETE CASCADE,
    domain TEXT NOT NULL,
    expected_ds JSONB NOT NULL,
    found_ds JSONB,
    state TEXT NOT NULL CHECK (state IN ('matched', 'mismatch', 'unavailable')),
    checked_at TIMESTAMPTZ NOT NULL,
    state_since TIMESTAMPTZ NOT NULL
);
