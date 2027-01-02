# 67 - Platform Algo Bot (Master + Top-Down Slave Agents)

Status: **IMPLEMENTED (PHASES 0-5,7 CODE), PHASE 6 IN PROGRESS (GATED, NO REAL SEND)** (this document is the implementation tracker)

## Goal

Build a platform-owned algorithmic trading bot ("master") that trades the platform's own capital. It runs on a fixed schedule (every 5 minutes), scans a configured symbol universe, asks every analysis slave for a top-down report, fuses the reports, and executes only when risk and agreement rules pass.

This is **not** the same as user-owned bots in `POST /bots` (`crates/api-gateway/src/bot_routes.rs`, `crates/db/src/bots.rs`). User bots are per-user (`user_id`) and trade user-connected broker accounts. The platform algo bot is platform-owned, platform-capital, and separately audited.

## Confirmed v1 defaults

- [x] Confirmed by user: master + slave-agent architecture.
- [x] Confirmed by user: each slave performs its own top-down analysis (doc 64 style).
- [x] Confirmed by user: reuse existing multitimeframe system (`MultiTimeframeObservation` / hierarchy), do not rebuild it.
- [x] Confirmed by user: concepts must be included (all concept families).
- [ ] Confirm venue/capital account for first deployment (recommended default: Binance, paper first).
- [ ] Confirm initial symbol universe (recommended default: configured liquid watchlist, not every listed symbol).

V1 operating defaults (unless changed):
- Mode: **paper first** (same decision path), then live.
- Cadence: every **5 minutes**.
- Universe: configured liquid watchlist.
- Ladder (coarsest -> finest): `4h, 1h, 15m, 5m` (add `1d` when available).
- The deterministic pipeline decides. An optional loop LLM (`PLATFORM_ALGO_LLM_ENABLED`) may only veto a deterministic entry or propose one when fusion says `WAIT`; it never overrides a hard gate (kill switch, slave veto, missing data, `NO_TRADE`), never changes sizing/stops/risk limits, and its absence or failure never blocks a run.
- Default decision on missing/conflicting/low-quality data: `WAIT` / `NO_TRADE`.

## Architecture

```text
Every 5 min
  -> Master scheduler
    -> load symbol universe
    -> for each symbol:
         build ONE MultiTimeframeObservation (doc 64)
         run ALL slaves in parallel (same observation, same as_of)
         normalize SlaveReports -> Evidence
         fuse (ensemble + hard rules)
         risk/capital gate
         execute (paper/live) OR no-trade
         persist audit (run + slave reports + decision + order/fill)
```

### Non-negotiable rules

- Each slave does top-down analysis on its own (coarse -> fine), not a single-timeframe signal.
- Use completed candles only; no look-ahead; keep data-quality/limitations (doc 64).
- Evidence strength is not probability. No fake confidence.
- Order-flow slaves use real trade ticks only; missing ticks = unavailable (not neutral).
- Kronos and research-lab are context/scenario only; they never vote for entry.
- Conflicts / bad data / risk breach => `WAIT` or `NO_TRADE`.
- Platform capital/account is isolated from user bots.

## Existing components to reuse (do not rebuild)

| Existing component | Path | Reuse |
|---|---|---|
| Multiscale observation | `crates/analytics-core/src/multiscale.rs` (`MultiTimeframeObservation`) | Shared top-down input for every slave |
| Hierarchy / disciplines | `crates/analytics-core/src/hierarchy.rs`, `disciplines.rs` | Per-discipline top-down analysis |
| Markov hierarchy | `crates/hierarchical-intelligence/src/lib.rs` (`analyze_hierarchy` / `HierarchicalMarkovConfig`) | Markov slave |
| Markov engines | `crates/markov-intelligence/src/*` | Regime/transition/volatility/duration/CTMC/order/MDP evidence |
| Ensemble fusion | `crates/ensemble-intelligence/src/lib.rs` (`Evidence`, `fuse`, `DecisionProposal`) | Master decision fusion |
| Opportunity scanner | `crates/analytics-core/src/opportunity_scanner.rs` (`scan_instrument`) | Setup candidate slave |
| Research lab | `crates/analytics-core/src/research_lab.rs` (`run_lab`) | Non-voting context slave |
| Concept engine | `crates/analytics-core/src/concepts.rs` + family modules | All concept-family slaves |
| Indicator/market-state/order-flow modules | `crates/analytics-core/src/*` (cvd/vwap/footprint/imbalance/absorption/vpin/liquidity/market_structure/etc.) | Microstructure slaves |
| Kronos pretrained forecast | `crates/kronos-intelligence/src/lib.rs` | Optional non-voting scenario slave |
| Trading/risk primitives | `crates/trading-engine/src/*` | Execution/risk gate reuse where safe |
| Auto-thesis logic (reference) | `crates/auto-thesis/src/lib.rs`, `crates/api-gateway/src/auto_thesis.rs` | Reference for deterministic setup lifecycle; do not couple user thesis to platform capital |

## Slave roster (all included; each top-down)

Every slave returns a `SlaveReport` with: `slave_id`, `symbol`, `as_of_ns`, `ladder`, `direction` (`bullish/bearish/neutral/unknown`), `strength` (0..1 evidence strength, not probability), `confidence`/`quality`, `setup` (optional), `invalidation` (optional), `per_frame` findings, `cross_frame` relations, `data_quality`, `limitations`, `veto` flags, `notes`.

### A. Discipline/model slaves (voting unless noted)

| Slave ID | Top-down pass | Existing function/module to call | Vote |
|---|---|---|---|
| `structure` | Structure hierarchy across ladder | `analytics_core::analyze_hierarchy(observation, "structure", model_version)` | Yes |
| `hidden_state` | HMM+drift regime hierarchy | `analytics_core::analyze_hierarchy(observation, "hidden_state", model_version)` | Yes |
| `bayesian` | Bayesian drift hierarchy | `analytics_core::analyze_hierarchy(observation, "bayesian", model_version)` | Yes |
| `volatility` | GARCH/volatility hierarchy | `analytics_core::analyze_hierarchy(observation, "volatility", model_version)` | Risk/veto (not directional entry) |
| `information` | Entropy/information hierarchy | `analytics_core::analyze_hierarchy(observation, "information", model_version)` | Yes (context weight) |
| `change_point` | CUSUM/change-point hierarchy | `analytics_core::analyze_hierarchy(observation, "change_point", model_version)` | Yes |
| `statistical` | Z-score/statistical hierarchy | `analytics_core::analyze_hierarchy(observation, "statistical", model_version)` | Yes |
| `markov_hierarchy` | 7 Markov engines per frame, conditioned coarse->fine | `hierarchical_intelligence::analyze_hierarchy(observation, &HierarchicalMarkovConfig::default())` | Yes |
| `scanner_setup` | Top-down setup candidate | `analytics_core::opportunity_scanner::scan_instrument(&InstrumentProfile, observation, model_version)` (+ auto-thesis setup logic as reference) | Yes (setup source) |
| `research_lab` | Per-frame research lab + cross-scale diagnostics | `analytics_core::research_lab::run_lab(observation, &LabConfig::default())` | No (context only) |
| `kronos` | Per-frame pretrained forecast scenario | `kronos_intelligence` forecast (existing route/tool logic) | No (scenario only, never votes) |

### B. Concept slaves (all families included; each top-down)

| Slave ID | Family | Existing source | Vote |
|---|---|---|---|
| `concept_smc` | SMC (`smc`) | `concepts` registry + SMC detectors (`smc.bos/choch/mss/order_block/fvg/liquidity_sweep/...`) | Yes |
| `concept_price_action` | Price action (`pa`) | `concepts` + PA detectors (`pa.breakout/retest/failed_breakout/compression_breakout/...`) | Yes |
| `concept_chart_patterns` | Chart patterns (`chart`) | `concepts` + chart pattern detectors | Yes |
| `concept_candles` | Candles (`candles`) | `concepts` + candlestick detectors | Yes (weak/context) |
| `concept_volume` | Volume (`volume`) | `concepts` + volume detectors | Yes (confirmation) |
| `concept_session` | Session (`session`) | `concepts` + session detectors | Context/veto by session |
| `concept_harmonics` | Harmonics (`harmonics`) | `concepts` + harmonics detectors | Yes |
| `concept_fib` | Fibonacci (`fib`) | `concepts` + fib detectors (`fib.ote` etc.) | Yes (location) |
| `concept_supply_demand` | Supply/Demand (`sd`) | `concepts` + SD detectors | Yes |
| `concept_order_flow` | Order flow concepts (`order_flow`) | `concepts` + order-flow concept detectors | Yes (real data only) |
| `concept_econ` | Econ/news (`econ`) | `concepts` + econ/news context routes/modules | Context/risk veto |

Implementation note: a single concept adapter can evaluate all families, but it must emit **one SlaveReport per family** so each concept family is an independent top-down slave.

### C. Microstructure slaves (real-data aware)

| Slave ID | Top-down pass | Existing module(s) | Vote |
|---|---|---|---|
| `orderflow_footprint_imbalance` | Footprint/imbalance by frame | `footprint.rs`, `imbalance.rs` | Yes (confirmation) |
| `orderflow_absorption` | Absorption by frame | `absorption.rs` | Yes (confirmation) |
| `orderflow_delta_cvd` | Delta/CVD divergence by frame | `delta.rs`, `cvd.rs`, `bar_delta.rs` | Yes |
| `orderflow_vpin` | VPIN toxicity by frame | `vpin.rs` | Risk/veto |
| `liquidity_sweeps_zones` | Liquidity pools/sweeps/zones by frame | `liquidity.rs`, `liquidity_forensics.rs`, `sr_zones.rs` | Yes |

## Phase tracker

| Phase | Name | Status | Notes |
|---|---|---:|---|
| 0 | Design/spec/tracker | DONE | This document |
| 1 | Contracts + DB schema + config structs | DONE | Crate + migration + db repo + tests done; DB integration test in `platform_algo_flow` |
| 2 | Slave runner + top-down adapters (all slaves) | DONE | All adapters incl. Kronos/context, all 11 concept families, deep real-tick orderflow; gateway wires real trade tape |
| 3 | Master fusion + risk/decision policy | DONE | Ensemble fusion + category weights/quorum + HTF/LTF conflict + explicit LTF trigger + veto/kill-switch/data gates, 11 tests |
| 4 | Platform-owned execution bridge (paper) | DONE | Sim fills/PnL ledger wired via run-once |
| 5 | Scheduler + symbol universe + ops API | DONE | Persisted-config 5-min loop, admin authZ, ops/audit routes, single-flight + symbol cap; server deploy verify pending |
| 6 | Live mode (gated) | IN PROGRESS | Gate/arm/shadow landed; real venue-send adapter still fail-closed (`adapter_not_wired`) |
| 7 | Hardening/observability | DONE (code/tests; deploy verify pending) | Metrics, alerts, replay/audit, runbook, failure drills, perf |

## Phase 1 implementation spec (start here)

### 1.1 New files/modules

- `crates/platform-algo/Cargo.toml` (new crate)
- `crates/platform-algo/src/lib.rs`
- `crates/platform-algo/src/config.rs` (bot config, ladder, universe, risk limits)
- `crates/platform-algo/src/slave.rs` (`SlaveReport`, `SlaveId`, `SlaveVote`, `FrameFinding`)
- `crates/platform-algo/src/master.rs` (decision contract only in phase 1; no loop yet)
- `crates/db/migrations/0027_platform_algo_bot.sql`
- `crates/db/src/platform_algo.rs` (insert/list runs, reports, decisions)
- Workspace wiring: `Cargo.toml` members/deps as needed.

Do not alter user bot behavior (`crates/db/src/bots.rs`, `bot_routes.rs`) except optional read-only integration points.

### 1.2 DB schema (proposed)

```sql
-- 0027_platform_algo_bot.sql
CREATE TABLE platform_algo_bots (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    mode TEXT NOT NULL, -- paper | live
    venue TEXT NOT NULL,
    status TEXT NOT NULL, -- active | paused | killed
    symbol_universe JSONB NOT NULL,
    ladder JSONB NOT NULL,
    cadence_sec INTEGER NOT NULL DEFAULT 300,
    capital DOUBLE PRECISION NOT NULL DEFAULT 0,
    max_daily_loss_pct DOUBLE PRECISION NOT NULL DEFAULT 2.0,
    max_position_pct DOUBLE PRECISION NOT NULL DEFAULT 5.0,
    kill_switch BOOLEAN NOT NULL DEFAULT FALSE,
    broker_account_ref TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE platform_algo_runs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    bot_id UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ,
    status TEXT NOT NULL, -- running | ok | error
    symbols_scanned INTEGER NOT NULL DEFAULT 0,
    decisions_count INTEGER NOT NULL DEFAULT 0,
    error TEXT
);

CREATE TABLE platform_slave_reports (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id UUID NOT NULL REFERENCES platform_algo_runs(id) ON DELETE CASCADE,
    bot_id UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    slave_id TEXT NOT NULL,
    as_of_ns BIGINT NOT NULL,
    ladder JSONB NOT NULL,
    direction TEXT NOT NULL,
    strength DOUBLE PRECISION NOT NULL DEFAULT 0,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0,
    vote_eligible BOOLEAN NOT NULL DEFAULT TRUE,
    veto BOOLEAN NOT NULL DEFAULT FALSE,
    data_quality JSONB NOT NULL,
    report JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE platform_algo_decisions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id UUID NOT NULL REFERENCES platform_algo_runs(id) ON DELETE CASCADE,
    bot_id UUID NOT NULL REFERENCES platform_algo_bots(id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    as_of_ns BIGINT NOT NULL,
    decision TEXT NOT NULL, -- BUY | SELL | WAIT | NO_TRADE
    score DOUBLE PRECISION NOT NULL DEFAULT 0,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 0,
    used_sources JSONB NOT NULL,
    ignored_sources JSONB NOT NULL,
    disagreements JSONB NOT NULL,
    explanation JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX platform_slave_reports_run_symbol_idx ON platform_slave_reports (run_id, symbol, slave_id);
CREATE INDEX platform_algo_decisions_run_symbol_idx ON platform_algo_decisions (run_id, symbol, as_of_ns DESC);
```

(Phase 4 adds platform order/fill/position tables; can reuse `live_orders` patterns but with platform ownership.)

### 1.3 Rust contracts (proposed)

```rust
pub enum SlaveDirection { Bullish, Bearish, Neutral, Unknown }
pub enum TradeDecision { Buy, Sell, Wait, NoTrade }

pub struct SlaveConfig {
    pub id: String,
    pub family: String,      // model | concept | orderflow | setup | context
    pub vote_eligible: bool, // false for research_lab/kronos
}

pub struct FrameFinding {
    pub timeframe: String,
    pub bias: SlaveDirection,
    pub strength: f64,       // evidence strength, not probability
    pub notes: Vec<String>,
    pub metrics: serde_json::Value,
}

pub struct SlaveReport {
    pub slave_id: String,
    pub symbol: String,
    pub as_of_ns: i64,
    pub ladder: Vec<String>,
    pub direction: SlaveDirection,
    pub strength: f64,
    pub confidence: f64,
    pub vote_eligible: bool,
    pub veto: bool,
    pub per_frame: Vec<FrameFinding>,
    pub cross_frame: serde_json::Value, // alignment/conflict/dependency
    pub setup: Option<serde_json::Value>,
    pub data_quality: serde_json::Value,
    pub limitations: Vec<String>,
    pub evidence: Vec<ensemble_intelligence::Evidence>,
}

pub struct MasterDecision {
    pub symbol: String,
    pub as_of_ns: i64,
    pub decision: TradeDecision,
    pub score: f64,
    pub confidence: f64,
    pub used_sources: Vec<String>,
    pub ignored_sources: Vec<String>,
    pub disagreements: Vec<String>,
    pub slave_reports: Vec<SlaveReport>,
    pub explanation: serde_json::Value,
}
```

### 1.4 Slave adapter mapping (exact existing calls)

| Slave | Adapter call (existing) |
|---|---|
| structure | `analytics_core::analyze_hierarchy(&obs, "structure", "1.0")` |
| hidden_state | `analytics_core::analyze_hierarchy(&obs, "hidden_state", "1.0")` |
| bayesian | `analytics_core::analyze_hierarchy(&obs, "bayesian", "1.0")` |
| volatility | `analytics_core::analyze_hierarchy(&obs, "volatility", "1.0")` |
| information | `analytics_core::analyze_hierarchy(&obs, "information", "1.0")` |
| change_point | `analytics_core::analyze_hierarchy(&obs, "change_point", "1.0")` |
| statistical | `analytics_core::analyze_hierarchy(&obs, "statistical", "1.0")` |
| markov_hierarchy | `hierarchical_intelligence::analyze_hierarchy(&obs, &HierarchicalMarkovConfig::default())` |
| scanner_setup | `analytics_core::opportunity_scanner::scan_instrument(&profile, &obs, "1.0")` |
| research_lab | `analytics_core::research_lab::run_lab(&obs, &LabConfig::default())` |
| concept_* (all families) | concept registry/detectors per frame from `analytics_core::concepts` + family modules; emit one report per family |
| orderflow_* | `footprint`/`imbalance`/`absorption`/`delta`/`cvd`/`bar_delta`/`vpin` modules per frame; real ticks only |
| kronos | `kronos_intelligence` forecast per frame (optional, non-voting) |

All adapters must set `vote_eligible=false` for `research_lab` and `kronos`.

### 1.5 Master fusion (phase 3 preview)

- Convert each voting `SlaveReport` into `ensemble_intelligence::Evidence` (category mapped by slave type).
- Call `ensemble_intelligence::fuse(&evidence, &RiskGate)`.
- Apply hard rules after fuse:
  - require HTF agreement (4h/1h) and LTF trigger (15m/5m)
  - veto on volatility/toxicity/kill-switch/data-quality failure
  - conflict or insufficient quorum => `WAIT/NO_TRADE`
  - only then emit executable paper/live intent

### 1.6 Safety checklist

- [ ] Platform bot cannot place user-bot orders and cannot use user broker accounts.
- [ ] Paper mode default.
- [ ] Kill switch stops new orders immediately.
- [ ] Daily loss / max exposure / cooldown enforced before order.
- [ ] Idempotent order key per `(bot_id,symbol,side,bar_close_ns)`.
- [ ] Every decision has persisted slave reports + final explanation.
- [x] No LLM dependency in the scheduler/execution path: the loop model is optional and env-gated, and a failed or missing call leaves the deterministic decision untouched.
- [ ] Kronos/research-lab cannot vote.

## Open decisions (need confirmation before phase 4/6)

- Venue/capital account for platform bot (Binance/Deriv/OANDA/Alpaca): ______
- Paper only or live later: ______
- Initial watchlist symbols: ______
- Cadence/ladders per venue: ______
- Who can pause/kill platform bot (admin role / config only): ______

## Phase 8 - Deterministic hedge legs and the LLM strategy lab

### Hedge legs (paper executor + backtester)

The engine now models a second leg per symbol. A position is either the
`primary` leg (opened from a master decision) or a `hedge` leg (opened by the
deterministic hedge rule). `platform_algo::executor::manage_hedge_leg` runs on
every bar, after the primary decision, in both the paper loop and the backtester:

- It opens **one** opposite-side hedge leg when the primary position is at least
  `trigger_pct` under water at the bar close (never on the primary's own entry bar,
  never when a hedge leg already exists for that primary position).
- Hedge notional is `ratio` x the primary entry notional, capped by
  `max_position_pct` of current equity.
- The hedge leg has its own stop/target (`stop_pct`, `target_pct`) and exits on them
  independently; it is closed at market as soon as the primary leg is gone
  (`primary_closed`), so a symbol never keeps an orphan leg.
- Hedge exits are risk-reducing and run even when the bot is paused; opening a hedge
  leg requires an active paper bot with the kill switch clear.
- Hedge legs do not consume `max_open_positions` (they reduce exposure) and an
  orphan hedge blocks a new primary entry on that symbol.

Env (paper bot): `PLATFORM_ALGO_HEDGE_ENABLED`, `PLATFORM_ALGO_HEDGE_TRIGGER_PCT`,
`PLATFORM_ALGO_HEDGE_RATIO`, `PLATFORM_ALGO_HEDGE_STOP_PCT`,
`PLATFORM_ALGO_HEDGE_TARGET_PCT`. The rule is **off by default**. A lab-promoted
candidate stores its execution config on the bot row (`platform_algo_bots.execution`)
and the run loop prefers it over the environment. A deployment starts from the config
the bot already runs with (environment defaults overlaid by the stored document) and
swaps the hedge rule only when the candidate proposed an enabled, in-range one - a
strategy that needs no hedge never switches hedging off for the whole bot.

Backtest reports now carry `hedge_entries` and `hedge_trades` per split.
Persistence: `crates/db/migrations/0038_platform_algo_position_legs.sql` adds
`platform_algo_positions.leg` and replaces the one-open-per-symbol index with a
one-open-per-(symbol, leg) index.

### LLM strategy lab

`crates/api-gateway/src/platform_algo_lab.rs` runs a full cycle:

1. the loop model invents ideas (`slug`, `name`, `thesis`, search queries, optional hedge parameters);
2. the platform researches each idea with its own web search (SearXNG via `state.web_search`, DuckDuckGo fallback);
3. the model turns idea + research into a machine-checkable spec - a rule set
   (`momentum|rsi|ema_trend|range_position|atr` conditions) or a vetted Pine-lite script;
4. `platform_algo::adapters::dynamic::validate_spec` rejects anything unsafe;
5. the deterministic backtester runs the lab candidate **and** the baseline roster on
   the same chronological train/holdout split;
6. a survivor must pass the holdout gates **and** not score worse than the baseline;
7. the row is stored in `platform_algo_lab_slaves` and, for a paper bot with
   `PLATFORM_ALGO_LAB_AUTO_APPLY_PAPER=true`, deployed as a runtime-registered slave.

The model only proposes. It cannot place an order, change risk limits, or bypass a
gate; live deployment additionally requires `PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE=true`
plus every live gate (`ensure_promotion_allowed`).

Details that decide whether a deployment is sane:

- The candidate is backtested under the execution config the bot really runs with
  (environment defaults overlaid by `platform_algo_bots.execution`), so the holdout
  verdict matches what the bot will actually do.
- A hedge proposal is applied only when it is enabled and every parameter is in
  range; an absent, disabled or out-of-range proposal keeps the bot's current rule.
- `promote` and `retire` act on the bot recorded in the row's `origin.bot_id`, not on
  whichever bot happens to be active, so a strategy cannot land on the wrong bot.
- A Pine-lite slave reads direction from the entry intents recorded on the most recent
  bar only, which is why the spec prompt asks for a state condition (`fast > slow`)
  rather than a one-off event such as `ta.crossover`.

Env: `PLATFORM_ALGO_LAB_MAX_IDEAS`, `PLATFORM_ALGO_LAB_MIN_HOLDOUT_TRADES`,
`PLATFORM_ALGO_LAB_MIN_HOLDOUT_RETURN_PCT`, `PLATFORM_ALGO_LAB_MAX_HOLDOUT_DRAWDOWN_PCT`,
`PLATFORM_ALGO_LAB_MIN_COMBINED_RETURN_PCT`, `PLATFORM_ALGO_LAB_AUTO_APPLY_PAPER`,
`PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE`, `PLATFORM_ALGO_LAB_SEARCH`,
`PLATFORM_ALGO_LAB_LOOKBACK_BARS`, `PLATFORM_ALGO_LAB_TRAIN_FRACTION`,
`PLATFORM_ALGO_LAB_MIN_COMPLETED_CANDLES`.

Routes: `POST /platform/algo/lab/run`, `GET /platform/algo/lab/slaves`,
`POST /platform/algo/lab/slaves/{id}/promote`, `POST /platform/algo/lab/slaves/{id}/retire`.
The autonomous scheduler calls the same cycle after its existing search job.

