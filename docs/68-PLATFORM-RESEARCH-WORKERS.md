# 68 — Platform research workers

The platform operator dashboard includes Symbol research controls. The same
operations are available through the operator-only API.

## Background jobs

- `POST /platform/algo/backtest/by-symbol` accepts `symbols`, an optional
  comma-separated `ladder`, `lookback_bars` and an optional strategy candidate.
  Each symbol receives a separate paper backtest and result.
- `POST /platform/algo/train` accepts `symbols`, an optional `timeframe`,
  `lookback_bars` and a `config` object matching `TrainingConfig`. The available
  trainer fits logistic regression, an MLP, k-means centroids and a two-level
  hierarchical HMM on OHLCV features.
- Both return a job id in `id`. Poll `GET /platform/algo/jobs/{id}` and request
  cancellation with `POST /platform/algo/jobs/{id}/cancel`.
- Jobs run one at a time in a blocking worker, separate from the gateway's
  asynchronous executor. Cancellation takes effect between symbols. An active
  symbol may finish and save its model before cancellation takes effect.
- Jobs and results are held in memory and become eligible for eviction 30 minutes after completion.
  Restarting the gateway loses job results. Trained artifacts are persisted in
  PostgreSQL by symbol and timeframe and restored at startup.
- `GET /platform/algo/models` lists loaded model metadata. Apply migration
  `0034_platform_algo_models.sql` before using training.

Example request bodies

```json
{"symbols":["BTCUSDT","ETHUSDT"],"timeframe":"15m","lookback_bars":1000}
```

```json
{"symbols":["BTCUSDT","ETHUSDT"],"ladder":"4h,1h,15m,5m","lookback_bars":500}
```

## Slave behavior and limitations

The platform roster includes instrument-specific strategy profiles, coupled
state-space research, advanced research, strategy intelligence, OHLC
representations, participant simulation, causal screening, options positioning,
L2 execution research and the trained baseline. Research outputs remain
non-voting until independently validated. The specialized strategy can produce
a setup when its symbol profile matches.

The gateway supplies recent venue book snapshots, aligned reference-market
candles and available Deribit chains. Missing inputs produce unavailable reports.
Options open interest is delayed by the provider. Dealer positioning and queue
estimates are proxies. The L2 module calculates quote OFI and a Kyle regression
when suitable trades exist. It also exposes conservative queue and
Almgren–Chriss schedule calculations with caller-supplied assumptions.

Historical backtests currently replay candles. They cannot recreate missing
historical trade ticks, L2 sequences or options chains. The existing venue book
synchronizer handles sequence reconstruction upstream. A historical order-flow
backtest requires a recorded, timestamped feed.

The optional neural worker provides separate training and model-level holdout
backtests for CNN, Transformer, VAE, LSTM, GRU, S4, Mamba, JEPA, deep clustering,
anomaly scoring, OHLC encoding and DeepLOB. See
[Neural research worker](69-NEURAL-RESEARCH-WORKER.md) for deployment and limits.
Kronos remains inference-only. The local OHLC encoder is not a pretrained
foundation model.
No research result is evidence of profitable trading without out-of-sample
validation. Models trained after a historical decision are excluded from that
decision.
