# Phase 5 - Scheduler + Symbol Universe + Ops API

Status: **IN PROGRESS** (minimal run-once/scheduler implemented)

## Objective
Run the platform algo bot on a 5-minute schedule over a configured symbol universe, with operator controls.

## Scope
- Scheduler loop, symbol universe config, admin/ops endpoints.
- Paper mode default.

## Files (planned)
- [ ] `crates/platform-algo/src/scheduler.rs`
- [ ] `crates/platform-algo/src/universe.rs`
- [ ] `crates/api-gateway/src/platform_algo_routes.rs`
- [ ] `crates/api-gateway/src/main.rs` / `lib.rs` wiring

## Tasks
- [x] 5-minute tick scheduler (env-driven, disabled by default; no overlap guard yet).
- [x] Load configured watchlist/universe (env: `PLATFORM_ALGO_SYMBOLS`).
- [x] For each symbol: load multiscale observation, run slaves, fuse, execute paper order/SL-TP management.
- [x] Persist run status/counts/errors (`platform_algo_*` tables via db repo).
- [x] Run-once endpoint: `POST /platform/algo/run-once`.
- [x] Analysis endpoint: `GET /platform/algo/analyze?symbol=BTCUSDT&...`.
- [ ] Admin routes: status/config/runs/decisions/kill-switch/pause/resume.
- [ ] AuthZ: platform/admin only (currently unauthenticated; must gate before production).
- [ ] Rate/concurrency limits per run.
- [ ] Integration test for one scheduled run with fixture data.

## Exit criteria
- Bot runs every 5 minutes in paper mode.
- Operator can inspect runs/decisions and pause/kill.
- Failures are isolated per symbol/slave.

## Notes / log
- 2026-12-24: Added `GET /platform/algo/analyze` and `POST /platform/algo/run-once` (persists bot/run/slave reports/decisions when DB configured). Added env-driven scheduler spawn (`PLATFORM_ALGO_ENABLED`, `PLATFORM_ALGO_SYMBOLS`, `PLATFORM_ALGO_LADDER`, `PLATFORM_ALGO_CADENCE_SEC`, `PLATFORM_ALGO_VENUE`), disabled by default.
- 2026-12-24: Run-once now reuses one `platform-master` bot per venue, executes paper decisions via Phase 4 executor, persists orders/positions, and honors kill switch/status/risk limits from the bot row. Paper capital env: `PLATFORM_ALGO_PAPER_CAPITAL` (default 10000); fees/slippage env: `PLATFORM_ALGO_FEE_BPS`, `PLATFORM_ALGO_SLIPPAGE_BPS`.

