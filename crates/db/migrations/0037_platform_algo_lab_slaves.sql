-- Lab-discovered strategies that can be deployed as runtime-registered slaves.
--
-- A row here is data, not code: the platform algo bot turns a 'promoted' row
-- into a voting slave at run time (platform-algo adapters::dynamic). Nothing is
-- executed from this table beyond the fixed rule set and vetted Pine-lite
-- programs, and the slug constraint keeps a lab row from ever shadowing a
-- built-in slave id.

CREATE TABLE platform_algo_lab_slaves (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    source TEXT,
    params JSONB NOT NULL DEFAULT '{}'::jsonb,
    timeframes JSONB NOT NULL DEFAULT '[]'::jsonb,
    vote_eligible BOOLEAN NOT NULL DEFAULT TRUE,
    status TEXT NOT NULL DEFAULT 'candidate',
    origin JSONB NOT NULL DEFAULT '{}'::jsonb,
    backtest JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT platform_algo_lab_slaves_kind CHECK (kind IN ('rules', 'pine')),
    CONSTRAINT platform_algo_lab_slaves_status
        CHECK (status IN ('candidate', 'promoted', 'retired', 'rejected')),
    CONSTRAINT platform_algo_lab_slaves_slug CHECK (slug ~ '^lab_[a-z0-9_]{1,60}$')
);

CREATE INDEX platform_algo_lab_slaves_status_idx
    ON platform_algo_lab_slaves (status, created_at DESC);
