-- 0030_platform_algo_live_ledger.sql
-- Full live ledger/audit support: fills/trades, account snapshots, operator actions.

CREATE TABLE IF NOT EXISTS platform_algo_fills (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id          UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    order_id        UUID REFERENCES platform_algo_orders(id) ON DELETE SET NULL,
    venue           TEXT NOT NULL,
    symbol          TEXT NOT NULL,
    trade_id        TEXT NOT NULL,
    client_order_id TEXT NOT NULL DEFAULT '',
    venue_order_id  TEXT NOT NULL DEFAULT '',
    side            TEXT NOT NULL CHECK (side IN ('buy','sell')),
    qty             DOUBLE PRECISION NOT NULL,
    price           DOUBLE PRECISION NOT NULL,
    quote_qty       DOUBLE PRECISION NOT NULL DEFAULT 0,
    fee             DOUBLE PRECISION NOT NULL DEFAULT 0,
    fee_asset       TEXT NOT NULL DEFAULT '',
    is_maker        BOOLEAN NOT NULL DEFAULT FALSE,
    traded_at       TIMESTAMPTZ,
    metadata        JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (venue, symbol, trade_id)
);
CREATE INDEX IF NOT EXISTS idx_platform_algo_fills_bot_created ON platform_algo_fills (bot_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_platform_algo_fills_order ON platform_algo_fills (order_id);

CREATE TABLE IF NOT EXISTS platform_algo_account_snapshots (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id          UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    venue           TEXT NOT NULL,
    balances        JSONB NOT NULL DEFAULT '{}'::jsonb,
    positions       JSONB NOT NULL DEFAULT '[]'::jsonb,
    drift           JSONB NOT NULL DEFAULT '[]'::jsonb,
    has_drift       BOOLEAN NOT NULL DEFAULT FALSE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_platform_algo_account_snapshots_bot_created ON platform_algo_account_snapshots (bot_id, created_at DESC);

CREATE TABLE IF NOT EXISTS platform_algo_operator_actions (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id      UUID REFERENCES platform_algo_bots(id) ON DELETE SET NULL,
    actor       TEXT NOT NULL DEFAULT '',
    action      TEXT NOT NULL,
    details     JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_platform_algo_operator_actions_bot_created ON platform_algo_operator_actions (bot_id, created_at DESC);

ALTER TABLE platform_algo_orders
    ADD COLUMN IF NOT EXISTS filled_qty DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS avg_fill_price DOUBLE PRECISION,
    ADD COLUMN IF NOT EXISTS fee_asset TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS last_reconciled_at TIMESTAMPTZ;
