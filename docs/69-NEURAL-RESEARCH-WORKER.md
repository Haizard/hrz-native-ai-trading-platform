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
cannot enable neural voting. The platform portfolio replay can also use screened
neural predictions when explicitly enabled.

## Portfolio replay

Use **Backtest portfolio** in Symbol research, or submit a background job to
`POST /platform/algo/backtest/portfolio`. All requested symbols share the paper
portfolio, capital, risk limits, execution assumptions and fusion timeline.
Poll `GET /platform/algo/jobs/{id}` for the result. For example

```json
{"symbols":["BTCUSDT","ETHUSDT"],"ladder":"4h,1h,15m,5m",
 "lookback_bars":2500,"neural_architectures":["cnn"],"neural_epochs":3,
 "neural_replay_mode":"walk_forward","neural_vote_enabled":true,
 "neural_min_history":1200,"neural_retrain_every":1000}
```

`walk_forward` trains temporary models on the strict historical prefix at each
fold boundary. Predictions between retraining points use that fold's model.
`checkpoints` instead uses only saved model versions available at the decision
time. Both modes produce point-in-time evidence. Models must pass the same
preliminary holdout screen to vote. With `neural_vote_enabled` omitted, outputs
remain research evidence. Candidate `slave_ids` must include `neural_research`
and/or `kronos` if a custom candidate is supplied. The default includes both.
The by-symbol endpoint accepts the same replay options and evaluates each
symbol independently. Without a replay mode, its existing neural holdout remains
a separate model-level report. `neural_cost_bps` applies to that holdout only.
Portfolio costs come from the candidate execution settings.

Walk-forward training can be expensive. The worker serializes training and
limits each timeframe to eight folds. Short histories may produce warmup warnings
or no predictions. DeepLOB requires retained ten-level books. Replay requests
have a one-hour worker timeout. Start with one symbol and architecture.

## Pretrained Kronos

The gateway ships the Kronos-mini and tokenizer-2k checkpoints in its container
and runs native CPU inference through the `kronos` slave. Weights are cached in
process. The default slave does not vote. Paper bots can explicitly enable
`kronos_vote_enabled` in bot configuration. For historical replay, set
`kronos_vote_enabled` on the request and configure `KRONOS_AVAILABLE_FROM_NS`
to the verified Unix nanosecond availability time of the deployed checkpoint.
Earlier decisions cannot use it. Verify the checkpoint's training-data cutoff
separately before interpreting historical results. The native implementation
uses deterministic argmax decoding. Rust tests compare tokenization, reconstruction
and next-token choices with two upstream PyTorch fixtures. Broader numerical
parity across complete forecasts remains unverified. Forecast strength is heuristic.
Live bots cannot enable Kronos voting. Native inference at every decision can
make long replays slow.

The dashboard checks worker availability when a neural model is selected.
Operators can also inspect `neural_health` in `GET /platform/algo/models`.

## Operational checks

Run the Python tests inside the CPU worker image:

```sh
docker compose -f docker-compose.yml -f docker-compose.neural.yml run --rm neural-worker python -m unittest discover -s /app -p 'test_*.py'
```

The GitHub Actions **Neural runtime validation** workflow runs CPU tests on
relevant pull requests. Run it manually on `main` with `cuda` enabled to build
and test the CUDA image on a trusted self-hosted Linux x64 runner labeled
`gpu`. The runner needs NVIDIA Container Toolkit and a compatible driver.
The CUDA test requires an actual device and trains and predicts with Mamba.
For a direct host check

```sh
docker build -f Dockerfile.neural.cuda -t neural-validation-cuda .
docker run --rm --gpus all -e NEURAL_VALIDATE_CUDA=1 --entrypoint python neural-validation-cuda -m unittest discover -s /app -p 'test_*.py' -v
```

CPU validation skips the CUDA-only test. A passing CPU run cannot establish
CUDA compatibility. The GPU test must pass on the target GPU environment.

Review job results, worker logs and container memory before increasing
epochs or symbol counts. Gateway inference has a short timeout and
degrades to an unavailable research report when the worker is slow or down.
Training and inference are not evidence of profitable trading. Validate
out of sample with realistic costs before considering any voting policy.
