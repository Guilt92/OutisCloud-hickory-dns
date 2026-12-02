-- Recovery codes are high-entropy one-time credentials. Only SHA-256 digests
-- are stored; deleting a row atomically consumes a code.
CREATE TABLE IF NOT EXISTS mfa_recovery_codes (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, code_hash)
);
