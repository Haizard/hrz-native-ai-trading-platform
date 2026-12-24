-- Platform-owned algo bot (master + top-down slave agents).
-- Separate from user-owned bots in `bots` table.
-- Phase 1: config/runs/reports/decisions only (no execution orders).

CREATE TABLE platform_algo_bots (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    mode TEXT NOT NULL, -- paper | live
    venue TEXT NOT NULL,
    status TEXT NOT NULL, -- active | paused | killed
    symbol_universe JSONB NOT NULL,
    ladder JSONB NOT NULL,
    cadence_sec INTEGER NOT NULL DEFAULT 300,
    capital DOUBLE PRECISION NOT NULL DEFAULT 0,
    max_daily_loss_pct DOUBLE PRECISION NOT NULL DEFAULT 2.0,
    max_position_pct DOUBLE PRECISION NOT NULL DEFAULT 5.0,
    max_open_positions INTEGER NOT NULL DEFAULT 3,
    symbol_cooldown_sec INTEGER NOT NULL DEFAULT 300,
    kill_switch BOOLEAN NOT NULL DEFAULT FALSE,
    broker_account_ref TEXT,
    slaves JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_algo_bots_mode CHECK (mode IN ('paper', 'live')),
    CONSTRAINT platform_algo_bots_status CHECK (status IN ('active', 'paused', 'killed')),
    CONSTRAINT platform_algo_bots_cadence CHECK (cadence_sec >= 60)
);

CREATE TABLE platform_algo_runs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id UUID NOT NULL REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ,
    status TEXT NOT NULL, -- running | ok | error
    symbols_scanned INTEGER NOT NULL DEFAULT 0,
    decisions_count INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    CONSTRAINT platform_algo_runs_status CHECK (status IN ('running', 'ok', 'error'))
);

CREATE INDEX platform_algo_runs_bot_started_idx
    ON platform_algo_runs (bot_id, started_at DESC);

CREATE TABLE platform_slave_reports (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id UUID NOT NULL REFERENCES platform_algo_runs (id) ON DELETE CASCADE,
    bot_id UUID NOT NULL REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    slave_id TEXT NOT NULL,
    as_of_ns BIGINT NOT NULL,
    ladder JSONB NOT NULL,
    direction TEXT NOT NULL, -- bullish | bearish | neutral | unknown
    strength DOUBLE PRECISION NOT NULL DEFAULT 0,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0,
    vote_eligible BOOLEAN NOT NULL DEFAULT TRUE,
    veto BOOLEAN NOT NULL DEFAULT FALSE,
    data_quality JSONB NOT NULL DEFAULT '{}'::jsonb,
    report JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_slave_reports_direction CHECK (
        direction IN ('bullish', 'bearish', 'neutral', 'unknown')
    )
);

CREATE INDEX platform_slave_reports_run_symbol_idx
    ON platform_slave_reports (run_id, symbol, slave_id);
CREATE INDEX platform_slave_reports_bot_symbol_idx
    ON platform_slave_reports (bot_id, symbol, created_at DESC);

CREATE TABLE platform_algo_decisions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id UUID NOT NULL REFERENCES platform_algo_runs (id) ON DELETE CASCADE,
    bot_id UUID NOT NULL REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    as_of_ns BIGINT NOT NULL,
    decision TEXT NOT NULL, -- BUY | SELL | WAIT | NO_TRADE
    score DOUBLE PRECISION NOT NULL DEFAULT 0,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0,
    used_sources JSONB NOT NULL DEFAULT '[]'::jsonb,
    ignored_sources JSONB NOT NULL DEFAULT '[]'::jsonb,
    disagreements JSONB NOT NULL DEFAULT '[]'::jsonb,
    explanation JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_algo_decisions_decision CHECK (
        decision IN ('BUY', 'SELL', 'WAIT', 'NO_TRADE')
    )
);

CREATE INDEX platform_algo_decisions_run_symbol_idx
    ON platform_algo_decisions (run_id, symbol, as_of_ns DESC);
CREATE INDEX platform_algo_decisions_bot_symbol_idx
    ON platform_algo_decisions (bot_id, symbol, created_at DESC);
