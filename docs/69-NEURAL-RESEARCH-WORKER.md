# 69 — Neural research worker and VPS deployment

The optional neural worker trains small per-source, per-symbol, per-timeframe
models. It runs in its own process and persists versioned checkpoints in a
volume. The platform gateway remains available when the worker is absent.
The `neural_research` slave reports point-in-time predictions as non-voting
research context by default. Paper bots can explicitly enable its vote after
reviewing the holdout results. The worker never places orders.

## Models

- CNN, Transformer, LSTM and GRU use a 32-bar OHLCV and volume-flow window.
- VAE adds a latent distribution and reconstruction loss.
- S4 uses a stable real diagonal-plus-rank-one state-space layer. S4D uses a
  simpler diagonal recurrence.
- JEPA predicts a future latent representation alongside the direction task.
- Deep clustering combines a clustering objective with the direction task.
- Anomaly scoring uses reconstruction error. The OHLC encoder uses masked
  reconstruction and is trained locally.
- DeepLOB uses ten levels per side, spatial convolutions and an LSTM. It
  requires chronological, genuine L2 snapshots.
- Mamba uses the optional CUDA image and the upstream mamba-ssm package.

These are compact research implementations. The OHLC encoder is not a
pretrained foundation model. Kronos remains a separate inference-only model.
The S4 and DeepLOB implementations are simplified research variants.

## Start on a CPU host

Generate a strong random secret and set `NEURAL_WORKER_TOKEN` in the deployment
environment. Keep it out of source control. The CPU overlay configures the
gateway URL and shared token and exposes no worker port to the host.

For the local Compose stack:

```sh
docker compose -f docker-compose.yml -f docker-compose.neural.yml up --build -d
```

For production, apply the worker service, volume, resource limits and gateway
environment variables from the overlay to the existing deployment. Keep the
existing production database and network configuration. Back up the
`neural_models` volume. The default Compose database credentials are for
local development only.

The CPU overlay limits the worker to 2 CPUs and 4 GiB. Adjust these limits
after measuring gateway, database and worker utilization. A 6-vCPU, 12-GB VPS
can run modest CPU inference and bounded training, subject to existing load.
Training all symbols and models concurrently is not appropriate on that
capacity. The supplied worker serializes training. The image and checkpoints
also consume disk space. No GPU is listed in the VPS specification, so Mamba
requires a separate CUDA-capable host or an upgraded plan.

For an NVIDIA host with the Container Toolkit, add
`-f docker-compose.neural.cuda.yml` to the Compose command. The CUDA image
has a substantially larger footprint and its build requires compatible
PyTorch, CUDA and Mamba dependencies. Verify the image on the target host.

## Train and backtest

Use Symbol research in the platform admin dashboard. Choose a model or all
models, epochs and symbols. The operator API accepts the same options:

```json
{"symbols":["BTCUSDT","ETHUSDT"],"timeframe":"15m","lookback_bars":1500,
 "neural_architectures":["cnn","transformer","jepa"],"neural_epochs":5}
```

`POST /platform/algo/train` trains the existing baseline and the requested
neural models. Poll `GET /platform/algo/jobs/{id}`. Results include individual
model errors, including unavailable CUDA or insufficient L2 data. Cancellation
takes effect between symbols. A running worker request can finish first.

`POST /platform/algo/backtest/by-symbol` accepts `neural_architectures`,
`neural_epochs` and `neural_cost_bps` alongside the regular backtest options.
The normal platform replay is returned with an additional `neural_holdout`
report. The neural report trains on the earlier 80% of windows, purges
overlapping training windows, and evaluates non-overlapping long/short
positions on the later holdout. Costs are a flat round-trip basis-point
assumption. This is a model-level simulation, separate from the platform's
portfolio replay. It does not model fills or exchange latency.

DeepLOB training loads up to 5,000 retained snapshots from the configured
`MARKET_HISTORY_SOURCE`, or matching live history if none are retained.
Ten levels on both sides and enough ordered snapshots are required.
The source identity is part of the checkpoint key. Without retained L2,
historical order-flow evaluation remains unavailable.

Checkpoints are versioned by actual training time. A decision only sees
checkpoints trained by its timestamp. This prevents future-trained models
from appearing in historical replay. The model-level holdout is available
for historical evaluation without publishing its temporary weights.

To opt in for a paper bot, send `PUT /platform/algo/config` with
`{"bot_id":"<paper-bot-id>","neural_vote_enabled":true}`. Set the flag to
false to disable voting. The preliminary screen requires at least 50 holdout
windows and 55% direction accuracy per model. Overlapping windows are
correlated, and this screen does not establish a trading edge. Live bots
cannot enable neural voting. The platform portfolio replay currently omits
neural votes, so use the separate neural holdout and paper runs for evaluation.

The dashboard checks worker availability when a neural model is selected.
Operators can also inspect `neural_health` in `GET /platform/algo/models`.

## Operational checks

Run the Python tests inside the CPU worker image:

```sh
docker compose -f docker-compose.yml -f docker-compose.neural.yml run --rm neural-worker python -m unittest discover -s /app -p 'test_*.py'
```

Review job results, worker logs and container memory before increasing
epochs or symbol counts. Gateway inference has a short timeout and
degrades to an unavailable research report when the worker is slow or down.
Training and inference are not evidence of profitable trading. Validate
out of sample with realistic costs before considering any voting policy.
