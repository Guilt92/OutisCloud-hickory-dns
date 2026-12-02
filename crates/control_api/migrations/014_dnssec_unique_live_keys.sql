-- A zone can have one active CSK and, during rollover, one replacement CSK.
-- Enforce this in PostgreSQL so concurrent enable/rollover requests cannot
-- create multiple signing generations after both observe the same old state.
-- Earlier checked-in migrations create zone DNSSEC settings, while the API's
-- runtime schema creates the key table. Create it here as well so either
-- migration path has the same constraints.
CREATE TABLE IF NOT EXISTS dnssec_keys (
    id UUID PRIMARY KEY,
    zone_id UUID NOT NULL REFERENCES zones(id) ON DELETE CASCADE,
    key_tag INTEGER NOT NULL,
    algorithm TEXT NOT NULL,
    public_key TEXT NOT NULL,
    key_file TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    retired_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_dnssec_keys_zone ON dnssec_keys(zone_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_dnssec_keys_one_active_per_zone
    ON dnssec_keys(zone_id) WHERE status = 'active';
CREATE UNIQUE INDEX IF NOT EXISTS idx_dnssec_keys_one_new_per_zone
    ON dnssec_keys(zone_id) WHERE status = 'new';
