-- Selected platform bot used for watching and automatic execution.
-- A singleton row stores the operator's chosen active bot so the scheduler
-- runs that bot (and its venue/account binding) instead of a hard-coded venue.
CREATE TABLE IF NOT EXISTS platform_algo_state (
    id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    active_bot_id UUID REFERENCES platform_algo_bots (id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO platform_algo_state (id, active_bot_id)
VALUES (1, NULL)
ON CONFLICT (id) DO NOTHING;
