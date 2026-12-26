-- Platform algo self-backtest/search storage and bot strategy config.
ALTER TABLE platform_algo_bots
    ADD COLUMN IF NOT EXISTS fusion JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS execution JSONB NOT NULL DEFAULT '{}'::jsonb;

CREATE TABLE IF NOT EXISTS platform_algo_backtests (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id          UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('backtest','search')),
    status          TEXT NOT NULL CHECK (status IN ('running','ok','error')),
    request         JSONB NOT NULL DEFAULT '{}'::jsonb,
    result          JSONB NOT NULL DEFAULT '{}'::jsonb,
    best_candidate  JSONB,
    objective_score DOUBLE PRECISION,
    net_return_pct  DOUBLE PRECISION,
    max_drawdown_pct DOUBLE PRECISION,
    warnings        JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at     TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_platform_algo_backtests_bot_created
    ON platform_algo_backtests (bot_id, created_at DESC);
