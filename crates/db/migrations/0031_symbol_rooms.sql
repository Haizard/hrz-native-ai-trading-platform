-- symbol_room_advocates: one advocate per (user, symbol) in the public chat.
CREATE TABLE IF NOT EXISTS symbol_room_advocates (
    user_id UUID NOT NULL,
    workspace_id UUID NOT NULL,
    symbol TEXT NOT NULL,
    joined_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, symbol),
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id) REFERENCES indicator_workspaces(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS symbol_room_advocates_symbol_idx
    ON symbol_room_advocates (symbol);
