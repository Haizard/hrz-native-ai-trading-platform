-- 0032_discipline_guard.sql
-- Paid add-on: user-configured, hard-enforced trading discipline across the
-- user's paper and live bots. Once active, a breach blocks new bots/orders and
-- auto-flattens the user's active bots until the next daily reset.

CREATE TABLE IF NOT EXISTS discipline_guard_configs (
    user_id                 UUID        PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    enabled                 BOOLEAN     NOT NULL DEFAULT FALSE,
    daily_max_loss_r        DOUBLE PRECISION NOT NULL DEFAULT 3.0
        CHECK (daily_max_loss_r > 0 AND daily_max_loss_r <= 20),
    max_trades_per_day      INTEGER     NOT NULL DEFAULT 8
        CHECK (max_trades_per_day > 0 AND max_trades_per_day <= 100),
    max_consecutive_losses  INTEGER     NOT NULL DEFAULT 3
        CHECK (max_consecutive_losses > 0 AND max_consecutive_losses <= 20),
    panic_window_sec        BIGINT      NOT NULL DEFAULT 600
        CHECK (panic_window_sec >= 60 AND panic_window_sec <= 86400),
    panic_max_trades        INTEGER     NOT NULL DEFAULT 3
        CHECK (panic_max_trades > 0 AND panic_max_trades <= 50),
    cooldown_sec            BIGINT      NOT NULL DEFAULT 900
        CHECK (cooldown_sec >= 0 AND cooldown_sec <= 86400),
    daily_reset_utc_hour    INTEGER     NOT NULL DEFAULT 0
        CHECK (daily_reset_utc_hour >= 0 AND daily_reset_utc_hour <= 23),
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS discipline_guard_daily_state (
    user_id             UUID        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    day_key             TEXT        NOT NULL,
    realized_r          DOUBLE PRECISION NOT NULL DEFAULT 0,
    trade_count         INTEGER     NOT NULL DEFAULT 0,
    consecutive_losses  INTEGER     NOT NULL DEFAULT 0,
    breached            BOOLEAN     NOT NULL DEFAULT FALSE,
    breach_code         TEXT,
    breach_reason       TEXT,
    breached_at         TIMESTAMPTZ,
    flattened           BOOLEAN     NOT NULL DEFAULT FALSE,
    cooldown_until      TIMESTAMPTZ,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, day_key)
);

CREATE TABLE IF NOT EXISTS discipline_guard_events (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     UUID        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    bot_id      UUID        REFERENCES bots (id) ON DELETE SET NULL,
    day_key     TEXT        NOT NULL,
    event_type  TEXT        NOT NULL,
    breach_code TEXT,
    reason      TEXT        NOT NULL,
    details     JSONB       NOT NULL DEFAULT '{}'::jsonb,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_discipline_guard_events_user_created
    ON discipline_guard_events (user_id, created_at DESC);
