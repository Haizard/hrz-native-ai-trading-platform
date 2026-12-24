-- Platform-owned algo bot live-mode gating (Phase 6).
-- Live mode is fail-closed by default: paper remains the execution path unless
-- a bot is explicitly armed and the runtime gates pass.

CREATE TABLE platform_algo_live_arms (
    bot_id UUID PRIMARY KEY REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    armed BOOLEAN NOT NULL DEFAULT FALSE,
    dry_run BOOLEAN NOT NULL DEFAULT TRUE,
    confirmation_hash TEXT,
    armed_by TEXT,
    reason TEXT,
    max_notional_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    max_orders_per_run INTEGER NOT NULL DEFAULT 0,
    armed_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_algo_live_arms_max_notional CHECK (max_notional_usd >= 0),
    CONSTRAINT platform_algo_live_arms_max_orders CHECK (max_orders_per_run >= 0)
);

ALTER TABLE platform_algo_orders
    ADD COLUMN IF NOT EXISTS execution_mode TEXT NOT NULL DEFAULT 'paper',
    ADD COLUMN IF NOT EXISTS venue_order_id TEXT,
    ADD COLUMN IF NOT EXISTS live_dry_run BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS venue_response JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE platform_algo_orders
    DROP CONSTRAINT IF EXISTS platform_algo_orders_execution_mode;
ALTER TABLE platform_algo_orders
    ADD CONSTRAINT platform_algo_orders_execution_mode
    CHECK (execution_mode IN ('paper', 'live_shadow', 'live'));

CREATE INDEX IF NOT EXISTS platform_algo_orders_venue_order_idx
    ON platform_algo_orders (bot_id, venue_order_id)
    WHERE venue_order_id IS NOT NULL;
