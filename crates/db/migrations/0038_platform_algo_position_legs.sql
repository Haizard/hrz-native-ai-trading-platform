-- Deterministic hedge legs for the platform algo paper executor.
--
-- The executor may hold one primary position and one opposite-side hedge leg
-- per symbol. The original partial unique index allowed a single open row per
-- bot/symbol, so it is replaced by a per-leg index plus a `leg` column.
-- Existing rows default to `primary`, which keeps their old meaning.

ALTER TABLE platform_algo_positions
    ADD COLUMN IF NOT EXISTS leg TEXT NOT NULL DEFAULT 'primary';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'platform_algo_positions_leg'
    ) THEN
        ALTER TABLE platform_algo_positions
            ADD CONSTRAINT platform_algo_positions_leg CHECK (leg IN ('primary', 'hedge'));
    END IF;
END $$;

DROP INDEX IF EXISTS platform_algo_positions_one_open_per_symbol;

CREATE UNIQUE INDEX IF NOT EXISTS platform_algo_positions_one_open_per_leg
    ON platform_algo_positions (bot_id, symbol, leg) WHERE status = 'open';
