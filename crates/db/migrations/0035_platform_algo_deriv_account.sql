-- Explicit Deriv options account chosen for platform algo automation.
-- The PAT stays in the environment; only the discovered account id and its
-- demo/real environment are persisted here so restarts keep the selection.
ALTER TABLE platform_algo_bots
    ADD COLUMN IF NOT EXISTS deriv_account_id TEXT,
    ADD COLUMN IF NOT EXISTS deriv_environment TEXT;

ALTER TABLE platform_algo_bots
    DROP CONSTRAINT IF EXISTS platform_algo_bots_deriv_environment;

ALTER TABLE platform_algo_bots
    ADD CONSTRAINT platform_algo_bots_deriv_environment
    CHECK (deriv_environment IS NULL OR deriv_environment IN ('demo', 'real'));
