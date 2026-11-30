-- Deterministic, AI-free pending setups for watched symbols (docs/66).
--
-- A row is created by the background thesis engine, updated as price observes
-- the entry/stop/target, and removed by the next scan once its use is over.
-- Decision fields are immutable; only status and settlement fields change.

CREATE TABLE auto_setups (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users (id),
    symbol TEXT NOT NULL,
    timeframe TEXT NOT NULL,
    direction TEXT NOT NULL,
    entry_low DOUBLE PRECISION NOT NULL,
    entry_high DOUBLE PRECISION NOT NULL,
    stop_low DOUBLE PRECISION NOT NULL,
    stop_high DOUBLE PRECISION NOT NULL,
    target_low DOUBLE PRECISION NOT NULL,
    target_high DOUBLE PRECISION NOT NULL,
    confidence DOUBLE PRECISION NOT NULL,
    evidence JSONB NOT NULL DEFAULT '[]'::jsonb,
    generated_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    status TEXT NOT NULL DEFAULT 'Pending',
    settled_at TIMESTAMPTZ,
    realized_return DOUBLE PRECISION,
    CONSTRAINT auto_setups_direction CHECK (
        direction IN ('Bullish', 'Bearish')
    ),
    CONSTRAINT auto_setups_status CHECK (
        status IN ('Pending', 'Triggered', 'Invalidated', 'TargetReached', 'Expired')
    ),
    CONSTRAINT auto_setups_settlement_pair CHECK (
        (status IN ('Pending', 'Triggered') AND settled_at IS NULL AND realized_return IS NULL)
        OR (status NOT IN ('Pending', 'Triggered') AND settled_at IS NOT NULL AND realized_return IS NOT NULL)
    )
);

CREATE INDEX auto_setups_user_symbol_idx
    ON auto_setups (user_id, symbol, generated_at DESC);

CREATE INDEX auto_setups_pending_idx
    ON auto_setups (user_id, symbol)
    WHERE status IN ('Pending', 'Triggered');
