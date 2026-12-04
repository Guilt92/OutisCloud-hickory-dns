CREATE TABLE IF NOT EXISTS dnssec_retirement_observations (
    zone_id UUID PRIMARY KEY REFERENCES zones(id) ON DELETE CASCADE,
    domain TEXT NOT NULL,
    active_key_id UUID NOT NULL,
    replacement_key_id UUID NOT NULL,
    resolver TEXT NOT NULL,
    cache_seconds INTEGER NOT NULL,
    checked_at TIMESTAMPTZ NOT NULL,
    eligible_since TIMESTAMPTZ
);
