# 09 — AI Agent System

## Purpose
Orchestrate LLM reasoning over structured market data (never raw calculation), retrieve
relevant Skills, walk multiple timeframes, and produce explainable trade theses and
validated Strategy DSL documents.

## Non-negotiable boundary
The agent **calls tools that return numbers; it never computes the numbers itself.**
If a question requires a calculation not yet exposed as a tool, add the calculation to
`analytics-core` and expose a new tool — never let the LLM approximate it in text.

## Tool registry
Expose `analytics-core` and `strategy-runtime`/`backtester` functionality as
LLM-callable tools with strict JSON schemas:

```
get_candles(symbol, timeframe, limit)
get_footprint(symbol, timeframe, count)
get_volume_profile(symbol, timeframe, range)
get_orderbook(symbol)
get_delta(symbol, timeframe)
get_cvd(symbol, timeframe)
get_vwap(symbol, timeframe)
detect_liquidity(symbol, timeframe)
detect_absorption(symbol, timeframe)
detect_imbalance(symbol, timeframe)
detect_market_structure(symbol, timeframe)
analyze_timeframe(symbol, timeframe)          -> MarketState
analyze_multi_timeframe(symbol, timeframes[]) -> per-timeframe MarketState + synthesis
analyze_multiscale(symbol, timeframes[], discipline) -> top-down Core Analytics result
analyze_markov_hierarchy(symbol, timeframes[]) -> seven-engine Markov regime ladder
analyze_market_conclusion(symbol, timeframes[], strategy?, include_kronos_forecast?) -> required master report + explainable top-down synthesis
analyze_heatmap(symbol, timeframes[])          -> five indicator families + top-down family conflicts
analyze_concepts_multiscale(symbol, timeframes[]) -> six raw per-frame indicator series; slope agreement is descriptive
reverse_engineer_market(symbol, timeframes[])     -> six-engine per-frame research hypotheses
kronos_forecast(symbol, timeframe)             -> optional pretrained single-frame scenario
backtest_strategy(strategy_doc, symbol, range) -> BacktestReport
backtest_similar_setups(skill_ref, conditions) -> historical base-rate stats
create_strategy_document(spec)                 -> validated StrategyDocument (or errors)
get_user_drawings(symbol)                      -> the user's saved drawings on that symbol
```

`get_user_drawings` (added 2026-09-22, closing `docs/19` row 19) is read-only and
user-scoped: the gateway attaches the caller's drawings to the agent request after
authentication, so the tool can only ever see the requesting user's own levels. The
drawings ride on `AskRequest`, never the wire.
Each tool's implementation is a thin wrapper calling the Rust functions from
`docs/05-ANALYTICS-ENGINE.md` / `docs/07-BACKTESTING-ENGINE.md` — no logic duplicated in
the agent layer.

The indicator heatmap contains the five chart taxonomy families (`trend`,
`momentum`, `volatility`, `volume`, and `statistical`) and their registered
indicator readings. Its top-down report anchors each directional family on the
highest available timeframe, checks lower frames against that family context,
and reports cross-family disagreement as mixed rather than averaging unlike
readings. Volatility remains risk context and does not vote on direction.
Trade theses require a successful `analyze_market_conclusion` result, which
includes the separate market-structure hierarchy and the same family report
alongside scanner, specialized strategy, hierarchical-confirmation opportunity
policy, jump, and optional calibration evidence. The master also reconciles confirmed chart patterns, liquidity
reclaims, and trade-backed order flow over the same completed timeframe ladder.
Supply/demand and support/resistance zones are reported per frame with their
geometry and overlap against the coarsest available zone context, not flattened
into directional votes. Footprint order flow requires real trade ticks; missing
or failed tick queries are reported as unavailable instead of inferred from
OHLCV. A failed or missing master result blocks thesis submission.

The master also includes the existing `MarketState` per frame (CVD, VWAP,
value-area profile, and structure), the seven-engine Markov hierarchy, and the
research lab's frame-local structural, participant-heuristic, hidden-state, and
seeded scenario findings. Each lane carries its own data provenance. Markov
direction is compared with the statistical hierarchy; an opposing direction
is reported as mixed, not averaged. Markov features use candle-derived
buy/sell splits, not trade-tick aggressors. Research-lab consensus and
bootstrap scenarios remain hypotheses, not trade votes. Kronos inference is
opt-in via `include_kronos_forecast`; it returns independent forecasts per
requested timeframe and remains scenario-only. The separate Baum-Welch
`fit_hierarchical_hmm` tool is never invoked by the master or thesis workflow.

For a consolidated market thesis, `analyze_market_conclusion` preserves the
statistical direction, Markov alignment, scanner and specialized setup
agreement/conflict, frame-local jump activity, research hypotheses, pattern and
liquidity-reclaim alignment, order-flow alignment, and optional historical
calibration as separate components. Jump activity is not a directional vote;
calibration only qualifies historical reliability; evidence strength is never
presented as probability. The thesis must carry forward the tool's conflicts
and data limitations rather than flattening the components into an unsupported
score.

## LLM client abstraction
```rust
#[async_trait]
pub trait LlmClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, AgentError>;
}
```
Support tool-calling in the request/response shape; implement at least one provider
first, keep the trait provider-agnostic so others can be added without touching the
orchestration logic.

## Providers and the primary model (multi-provider)

Two wire formats, one trait:

* **AWS Bedrock (Converse)** — the original provider; `crates/ai-agent/src/providers/bedrock.rs`.
* **Chat Completions (one adapter, many vendors)** — `crates/ai-agent/src/providers/openai_compat.rs`
  speaks for OpenAI, Anthropic, OpenRouter, DeepSeek, Grok/xAI, HuggingFace, and any
  OpenAI-compatible gateway (Codex endpoints, vLLM, LiteLLM, Ollama). Adding a vendor of
  this family is a `ProviderId` variant plus a base URL — never a second tool-call translation.

**The deployment's primary model** comes from the environment, set once per deployment:

| Variable | Meaning |
| --- | --- |
| `AI_PROVIDER` | `bedrock` (default, keeps the `AWS_BEDROCK_*` contract), `openai`, `anthropic`, `openrouter`, `deepseek`, `grok`, `huggingface`, `openai-compat` |
| `AI_MODEL` | Model id as the provider spells it (required for `openai-compat`) |
| `AI_API_KEY` | The provider's API key (not needed for `bedrock`) |
| `AI_BASE_URL` | Endpoint override; required for `openai-compat` |
| `AI_TIMEOUT_SECS` | Per-request timeout, default 180 |

**Per-user override (bring your own model).** A signed-in user can store their own
provider, model and API key via `PUT /agent/provider-config`. The key is sealed with the
platform key-encryption key (`BROKER_KEK` — the same vault that seals exchange API keys,
scope `(user_id, "ai-provider")`) and is never returned to any client; `GET` answers with
provider/model/base_url and a `has_key` boolean. Resolution order on every agent path
(`POST /agent/ask`, `POST /agent/generate-strategy`, `/ws/agent`):

1. the user's stored config, decrypted server-side and built into a client;
2. the deployment primary (above);
3. a 503 naming exactly what is missing.

## Multi-timeframe reasoning pipeline
1. Determine the timeframe ladder relevant to the user's request (default or from the
   active Skill).
2. Call `analyze_timeframe` for each, top-down (e.g. 1D → 4H → 1H → 5M).
3. Synthesize: macro trend/context at the top, narrowing to entry trigger at the bottom
   — mirroring the worked example in `01-ARCHITECTURE-OVERVIEW.md`.
4. If a Skill's rule set is fully satisfied, optionally call
   `backtest_similar_setups()` for a historical base rate before finalizing the thesis.

## The explainable-thesis object
```rust
pub struct TradeThesis {
    pub confidence_pct: f64,
    pub higher_timeframe_checks: Vec<ConditionCheck>,   // ✓/✗ with description
    pub order_flow_checks: Vec<ConditionCheck>,
    pub entry: PriceZone,
    pub stop: PriceZone,
    pub target: PriceZone,
    pub risk_reward: f64,
    pub invalidation: String,
    pub skill_used: Option<String>,
    pub historical_similar_setups: Option<u32>,
    pub historical_win_rate: Option<f64>,
    pub narrative: String,   // natural-language explanation, generated last from the above
}
```
The narrative field is generated **from** the structured fields, never the other way
around — the numbers are ground truth; the prose explains them.

Each leg is a `PriceZone { low, high }`: a price *area*, the way a trader marks a level,
with `low == high` meaning exactly one price, `risk_reward` computed midpoint to
midpoint, and every one of the six edges grounded against the prices the tools reported.

## Strategy generation from natural language
User describes a setup in plain language → agent drafts a `StrategyDocument` → runs it
through `strategy-dsl`'s validator (`docs/06-STRATEGY-DSL.md`) → on validation failure,
agent is given the specific error and retries → on success, offers backtest/create-bot
next steps. The agent must never hand a document straight to the sandbox without this
validation round-trip.

## Multi-agent decomposition (Phase 5 stretch goal, design for it, build incrementally)
Rather than one monolithic agent, structure responsibilities so they can be split into
specialized agents later without a redesign:
- **Market Analyst** — "what's happening" (calls `analyze_*` tools).
- **Strategy Agent** — "does this satisfy the user's stated methodology" (consults
  Skills).
- **Backtesting Agent** — "did this work historically" (calls backtest tools).
- **Risk Agent** — "is this trade acceptable" (consults `docs/15-RISK-COMPLIANCE.md`
  limits).
- **Master/Orchestrator** — combines the above into the final `TradeThesis`.
Phase 5 may implement this as one agent with clearly separated internal steps; splitting
into literal separate agent processes is an optimization for later, not a Phase 5
requirement.

## Done criteria
- A natural-language request produces a `TradeThesis` whose numeric fields are all
  traceable to specific tool calls (log every tool call + its raw result alongside the
  final thesis for auditability).
- A natural-language strategy request produces a validated `StrategyDocument` or a
  clear, specific validation error — never a silently-invalid document.
