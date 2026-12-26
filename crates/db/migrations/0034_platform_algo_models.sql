-- Latest trained artifact per symbol and timeframe.
CREATE TABLE platform_algo_models (
    symbol TEXT NOT NULL,
    timeframe TEXT NOT NULL,
    trained_at_ns BIGINT NOT NULL,
    artifact JSONB NOT NULL,
    PRIMARY KEY (symbol, timeframe)
);
