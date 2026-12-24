-- Platform-owned paper execution ledger (Phase 4).
-- Orders, fills (embedded in orders for paper), and positions for platform
-- capital only. Isolated from user-owned bot tables (`bots`, `trades`, ...).

CREATE TABLE platform_algo_orders (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id UUID NOT NULL REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    run_id UUID REFERENCES platform_algo_runs (id) ON DELETE SET NULL,
    decision_id UUID REFERENCES platform_algo_decisions (id) ON DELETE SET NULL,
    client_order_id TEXT NOT NULL,
    symbol TEXT NOT NULL,
    action TEXT NOT NULL, -- entry | exit
    side TEXT NOT NULL, -- buy | sell
    quantity DOUBLE PRECISION NOT NULL CHECK (quantity > 0),
    price DOUBLE PRECISION NOT NULL CHECK (price > 0),
    notional DOUBLE PRECISION NOT NULL DEFAULT 0,
    fee DOUBLE PRECISION NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'filled', -- intent | filled | rejected | cancelled
    reason TEXT,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    filled_at TIMESTAMPTZ,
    CONSTRAINT platform_algo_orders_action CHECK (action IN ('entry', 'exit')),
    CONSTRAINT platform_algo_orders_side CHECK (side IN ('buy', 'sell')),
    CONSTRAINT platform_algo_orders_status CHECK (status IN ('intent', 'filled', 'rejected', 'cancelled')),
    CONSTRAINT platform_algo_orders_idempotency UNIQUE (bot_id, client_order_id)
);

CREATE INDEX platform_algo_orders_bot_symbol_idx
    ON platform_algo_orders (bot_id, symbol, created_at DESC);
CREATE INDEX platform_algo_orders_run_idx
    ON platform_algo_orders (run_id);

CREATE TABLE platform_algo_positions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id UUID NOT NULL REFERENCES platform_algo_bots (id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL, -- long | short
    status TEXT NOT NULL DEFAULT 'open', -- open | closed
    quantity DOUBLE PRECISION NOT NULL CHECK (quantity > 0),
    entry_price DOUBLE PRECISION NOT NULL CHECK (entry_price > 0),
    stop_loss DOUBLE PRECISION,
    take_profit DOUBLE PRECISION,
    entry_fee DOUBLE PRECISION NOT NULL DEFAULT 0,
    exit_price DOUBLE PRECISION,
    exit_fee DOUBLE PRECISION NOT NULL DEFAULT 0,
    realized_pnl DOUBLE PRECISION,
    exit_reason TEXT,
    opened_decision_id UUID REFERENCES platform_algo_decisions (id) ON DELETE SET NULL,
    open_order_id UUID REFERENCES platform_algo_orders (id) ON DELETE SET NULL,
    close_order_id UUID REFERENCES platform_algo_orders (id) ON DELETE SET NULL,
    opened_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at TIMESTAMPTZ,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_algo_positions_side CHECK (side IN ('long', 'short')),
    CONSTRAINT platform_algo_positions_status CHECK (status IN ('open', 'closed'))
);

-- One open position per bot/symbol.
CREATE UNIQUE INDEX platform_algo_positions_one_open_per_symbol
    ON platform_algo_positions (bot_id, symbol) WHERE status = 'open';

CREATE INDEX platform_algo_positions_bot_status_idx
    ON platform_algo_positions (bot_id, status, opened_at DESC);
CREATE INDEX platform_algo_positions_bot_closed_idx
    ON platform_algo_positions (bot_id, closed_at DESC);
