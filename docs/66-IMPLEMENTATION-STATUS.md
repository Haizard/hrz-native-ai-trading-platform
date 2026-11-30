# 66. Implementation status of the market reverse-engineering discussion

This records what from `reverse engeneering.md` is actually implemented, what
is deliberately not, and how to reach each capability. It is written so a
reader can distinguish working code from research intent.

## Implemented

| Discussion item | Where | Exposed as |
|---|---|---|
| Synchronized multiscale observations, no look-ahead, data quality | `analytics-core/src/multiscale.rs` | `MultiTimeframeObservation` |
| Top-down analysis with higher-frame reinforcement/veto | `analytics-core/src/hierarchy.rs` | `HierarchicalAnalyzer`, `conditioned_lower` |
| Deterministic discipline adapters (11) | `analytics-core/src/disciplines.rs` | `structure`, `hidden_state`, `bayesian`, `volatility`, `information`, `change_point`, `statistical`, `representation`, `nonlinear`, `bayesian_online`, `rough_volatility` |
| Cross-scale categorical dependence and reconstruction | `analytics-core/src/cross_scale.rs` | `reconstruct_multiscale`, `measure_dependency` |
| Six-engine market reverse-engineering lab | `analytics-core/src/research_lab.rs` | `run_lab`, agent tool `reverse_engineer_market` |
| Deterministic NEURO-MARKET primitives (masked reconstruction, signatures, similarity) | `analytics-core/src/neuro_market.rs` | `representation` discipline |
| Transfer entropy, Hurst/Haar/recurrence, particle filter, BOCPD, EGARCH | `analytics-core/src/research_methods.rs` | `transfer_entropy`, `hurst_exponent`, `particle_filter`, `bocpd`, `egarch`, plus `nonlinear`, `bayesian_online`, `rough_volatility` disciplines |
| Participant simulation, participant/dealer proxies, cross-market TE | `analytics-core/src/market_mechanics.rs` | `simulate_participants`, `estimate_participant_mix`, `estimate_dealer_state`, `cross_market_transfer_entropy` |
| Hierarchical coupling of the seven Markov engines | `crates/hierarchical-intelligence` | `analyze_markov_hierarchy` tool |
| Strategy Intelligence Framework: per-chart policies, unified pipeline, discovery | `analytics-core/src/strategy_intelligence.rs` | `unify_opportunities` tool |
| Market Opportunity Memory | `analytics-core/src/opportunity_memory.rs`, migration `0024/0025` | `OpportunityMemory` core + `POST/GET /analytics/opportunities`, `/settle` |
| Five-stage opportunity scanner and setup proposals | `analytics-core/src/opportunity_scanner.rs` | `scan_instrument`, `SetupProposal` |
| Chronological validation with ablations, regimes and costs | `analytics-core/src/validation.rs` | `compare_hierarchies`, `validate_history` example, `cargo xtask validate-hierarchy` |
| Outcome recording and drift/promotion gate | `analytics-core/src/continuous_learning.rs`, migration `0023` | `POST /analytics/predictions`, `/settle`, `GET /analytics/drift` |
| Agent tools | `ai-agent/src/tools.rs`, `modes.rs` | `analyze_multiscale`, `analyze_heatmap`, `reverse_engineer_market`, `analyze_markov_hierarchy`, `unify_opportunities`, `kronos_forecast`, `fit_hierarchical_hmm` |
| HTTP and shell | `api-gateway/src/multiscale_routes.rs`, `analytics_routes.rs`, `kronos_routes.rs`, `frontend/app/app.js` | `GET /scan/multiscale`, `/analytics/*`, `GET /kronos/forecast`, **Core scan** button, chart overlays |

## Remaining research items — now implemented

| Discussion item | Where | Exposed as |
|---|---|---|
| Hierarchical/coupled hidden states and switching state-space | `analytics-core/src/hierarchical_state_space.rs` | `analyze_coupled_states`, `switching_kalman` |
| Genuine EM-trained hierarchical HMM (higher state conditions lower transitions) | `crates/hierarchical-intelligence/src/hierarchical_hmm.rs` | `fit_hierarchical_hmm`, agent tool `fit_hierarchical_hmm` |
| Options positioning and dealer behaviour | `analytics-core/src/options_positioning.rs` | `analyze_positioning` from a supplied chain |
| Rough volatility | `analytics-core/src/complexity_methods.rs` | `rough_volatility` |
| Full transfer-entropy market network | `analytics-core/src/complexity_methods.rs` | `market_network` |
| Fractal/multifractal and recurrence quantification | `analytics-core/src/complexity_methods.rs` | `multifractal_exponents`, `recurrence_quantification` |
| Market manipulation / liquidity engineering | `analytics-core/src/liquidity_forensics.rs` | `analyze_liquidity_forensics` |
| Strategy discovery with validation | `analytics-core/src/strategy_discovery.rs` | `validate_discovered_rules` |

## Pretrained neural inference (no training step)

- `crates/kronos-intelligence` loads the MIT-licensed pretrained Kronos-mini
  checkpoint (~16 MB) and Kronos-Tokenizer-2k (~16 MB) from `models/kronos` and
  implements the full forward pass in pure Rust: hierarchical token embedding,
  temporal embeddings, four Transformer blocks with RoPE, dual s1/s2 heads,
  dependency-aware cross-attention, the binary spherical tokenizer and
  deterministic argmax autoregressive generation.
- Exposed as the agent tool `kronos_forecast(symbol, timeframe, lookback?, horizon?)`.
  No training, Python runtime, GPU or external service is involved.
- The forecast is research output only. It is not validated for QUANTERA's
  instruments and is never a trading signal.

## Thesis-to-chart setup zones

After any accepted directional thesis, the agent writes three chart objects from
the finalized thesis numbers: a green `demand_zone` for entry, a pink
`supply_zone` for stop (reversed for shorts), and a green `demand_zone` for the
take-profit area. They are time-bounded filled rectangles, not full-width bands:
their price edges touch so the three zones read as one contiguous setup region,
they begin 15 minutes behind the current price area where the entry may be
reached, and they run forward according to the decision timeframe (4h for 5m
setups up to 21 days for daily/weekly), so a pending setup can mature hours or
days later. A stand-aside thesis draws nothing. A **pending** thesis is allowed: it keeps its
levels while price waits to reach the entry (optionally for a stated `wait_minutes`), and only its structural sanity is
checked because its target may sit outside the candles read so far. Old setup
zones are deleted when a new thesis supersedes them. Writes are best-effort and
carry provenance with the thesis confidence. The SMC skill now names the new
evidence tools and states that setup zones are auto-drawn, so the model stops
duplicating them with `create_drawing`.

The zones have a fixed width — six decision-timeframe bars behind and twenty-four ahead — so they do not grow into long forecast ribbons. They are always sent to the chart even when the AI layer is toggled off, so a refresh keeps them visible. The SMC skill no longer draws range/target hlines or a position tool; only the structure objects and the thesis zones remain.

Confidence is robust to provider formatting: any nested field whose name
contains "confidence" is accepted as a number or percentage string, and when no
value is supplied Rust derives one from the cited check statuses instead of
rejecting the thesis. The Core Analytics prelude runs `analyze_multiscale`,
`analyze_heatmap`, `analyze_markov_hierarchy`, `fit_hierarchical_hmm`,
`reverse_engineer_market`, `kronos_forecast` and `unify_opportunities` in Rust
on every run before the model speaks, so the platform's own evidence is always
present in the trace and handed to the model as a tool result. The
accepted thesis's narrative names the evidence engines used and an
`evidence_summary` trace entry records them, so the shell's step log shows the
work.

## Automatic watchlist thesis engine (no AI)

A background task in `api-gateway/src/auto_thesis.rs` scans every enabled watch
monitor every 60 seconds using only closed candles already in memory, generates
pending setups with `crates/auto-thesis`, stores them in migration `0026`, draws
their zones for the owning user, settles them as price reaches the entry/stop/
target or the pending window expires, and removes their zones when the use is
over. `GET/POST /auto-setups` lists or forces a scan; the watchlist pane shows
the pending setups. No LLM is involved.

## Not implemented (deliberate)

- **Training neural networks locally.** The choice was to use pretrained
  weights and deterministic encoders, not to train on this machine. Future
  work could train a dedicated model, but it is not required to use the neural
  feature.
- **Universal multi-broker scanner across Forex/equities.** The funnel and
  instrument profiles exist; live data sources are still Binance/Deriv gold.
- **Full agent-based market simulation as a live signal.** The four-class
  simulation is a research instrument; it is not fitted to a venue or used to
  make decisions.
- **Real options/dealer data feeds.** Proxies accept a caller-supplied chain;
  the platform does not fetch options data.
- **Automatic execution from Core Analytics findings.** Setups remain proposals
  behind strategy rules and the existing risk/live gate.
- **Promoted multiscale signal.** Validation does not support promotion
  (`docs/65`).

## Validation outcome

- Aggregate: no hierarchy variant consistently beats a single-timeframe
  baseline across five independent instruments.
- Post-hoc ranging-market hidden-state benefit survived a two-instrument
  holdout but **failed on an untouched older time window**.
- Every variant is net-negative after a 10 bps round-trip cost; slippage is not
  modelled. No trading edge is claimed.

## Running locally

```
cargo build -p api-gateway
DATABASE_URL=postgresql://macbook@127.0.0.1:5432/ai_trading \
BIND_ADDR=127.0.0.1:8080 MARKET_FEED=binance RUN_MIGRATIONS=true \
target/debug/api-gateway
node frontend/dev-proxy.js 3000
```

Open http://127.0.0.1:3000. The scan panel's **Core scan** button calls
`GET /scan/multiscale` with a 4H/1H/15M/5M ladder and injects any proposed
entry/stop/target overlays into the next chart scene.

Hosting is intentionally left to the account owner. No Hostless configuration
was changed during this implementation pass.
