# Platform Algo Bot - Phase Tracker

Master spec: `../67-PLATFORM-ALGO-BOT.md`

Goal: platform-owned algo bot (master) + top-down slave analysts (all models/concepts) running every 5 minutes, paper-first.

## Status

| Phase | File | Status |
|---|---|---|
| 0 | `PHASE-0-DESIGN-SPEC.md` | DONE |
| 1 | `PHASE-1-CONTRACTS-DB-CONFIG.md` | DONE (DB-backed integration test in `platform_algo_flow` on server) |
| 2 | `PHASE-2-SLAVE-RUNNER-TOPDOWN.md` | DONE (all adapters + deep real-tick orderflow + gateway tape wiring) |
| 3 | `PHASE-3-MASTER-FUSION-RISK.md` | DONE (category weights/quorum, HTF/LTF conflict + LTF trigger, veto, tests) |
| 4 | `PHASE-4-PAPER-EXECUTION-BRIDGE.md` | DONE (paper executor + ledger wired) |
| 5 | `PHASE-5-SCHEDULER-UNIVERSE-OPS.md` | DONE (admin authZ, ops routes, overlap/symbol limits, persisted-config scheduler; server deploy verification pending) |
| 6 | `PHASE-6-LIVE-MODE-GATED.md` | IN PROGRESS (gated framework; real send fail-closed) |
| 7 | `PHASE-7-HARDENING-OBSERVABILITY.md` | DONE (code/tests complete; server deploy + live alert verification pending) |

## Global rules

- Reuse existing multiscale system (`MultiTimeframeObservation`, hierarchy) - do not rebuild.
- Every slave does its own top-down analysis (coarse -> fine).
- Include all concept families (one top-down report per family).
- No LLM in trading loop.
- No trade on conflict / bad data / risk breach (`WAIT`/`NO_TRADE`).
- Platform capital isolated from user bots.
- Kronos + research-lab are non-voting context only.

## Autonomous lab and Telegram

The normal scheduler keeps scanning the configured symbol universe. When
`PLATFORM_ALGO_ENABLED=true`, the autonomous lab also starts unless
`PLATFORM_ALGO_LAB_ENABLED=false` is set. It runs independently of the trading
cadence (daily by default), queues the existing per-symbol baseline and optional
neural training job, then runs the deterministic slave/fusion search on a
chronological train/holdout split. The configured AI provider can select a
bounded subset of allowlisted slaves to explore; missing or invalid AI output
falls back to the deterministic search universe. AI text never supplies orders
or bypasses risk gates.

Promotion is automatic only for an active paper bot with its kill switch clear,
at least 10 holdout trades, positive holdout and combined net return, and holdout
drawdown no greater than 20% (both thresholds are configurable with
`PLATFORM_ALGO_LAB_MIN_HOLDOUT_TRADES` and
`PLATFORM_ALGO_LAB_MAX_HOLDOUT_DRAWDOWN_PCT`). The lab changes the slave set and
fusion policy only; it does not change capital or risk limits. Live promotion is
off by default. `PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE=true` permits a qualifying
candidate to update an active live bot only while its existing explicit live
arm, environment gates, notional cap, venue allowlist, and dry-run controls all
pass.

When `TELEGRAM_BOT_TOKEN` and `TELEGRAM_CHAT_ID` are configured, the gateway
sends trade open/close activity and periodic account summaries. `TELEGRAM_CHAT_ID`
can contain comma-separated IDs so each person who starts the bot can receive a
private copy without sharing a group. Paper equity is
marked from the paper ledger. A live balance is labeled unavailable unless the
platform has received a fresh exchange account snapshot; configured allocation
is not presented as exchange balance. Telegram delivery is best-effort and does
not block trading.

