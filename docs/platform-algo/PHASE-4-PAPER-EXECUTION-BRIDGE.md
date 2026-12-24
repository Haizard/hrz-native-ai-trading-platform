# Phase 4 - Platform-Owned Execution Bridge (Paper)

Status: **IN PROGRESS** (core paper ledger + executor implemented and wired)

## Objective
Execute master decisions in paper mode using platform-owned bot state, with full audit and PnL tracking.

## Scope
- Paper mode only.
- Platform-owned account/capital model (not user bots).

## Files (planned)
- [x] `crates/platform-algo/src/executor.rs`
- [x] `crates/platform-algo/src/portfolio.rs`
- [x] `crates/db/migrations/0028_platform_algo_orders.sql` (or next migration)
- [x] `crates/db/src/platform_algo.rs` (order/fill/position methods)

## Tasks
- [x] Define platform paper order/fill/position records.
- [x] Convert `MasterDecision` -> order intent (size, side, SL/TP from setup/risk rules).
- [x] Reuse trading-engine/risk primitives where safe (platform uses its own pct-of-equity risk gate because `RiskEngine` is R/strategy oriented; paper fill simulation is deterministic here).
- [x] Enforce kill switch, max daily loss, max position %, cooldown, idempotency.
- [x] Simulate fills and update PnL/position state.
- [x] Persist order intent/fill/result with decision linkage.
- [x] Add tests for idempotency, risk blocks, and PnL accounting.

## Exit criteria
- Paper decisions can open/manage/close positions safely.
- All orders are idempotent and auditable.
- No user-bot tables/routes affected.

## Notes / log
- 2026-12-24: Implemented `portfolio.rs` (positions, fees, realized/unrealized PnL, UTC daily PnL) and `executor.rs` (paper order intents, sizing by `max_position_pct` of equity, setup-derived SL/TP or fallback pct brackets, stop/target/opposite-signal exits, idempotency key `bot:symbol:action:side:bar_close`, risk gates for kill switch/paused/max daily loss/max open positions/cooldown/live-mode block).
- Added migration `0028_platform_algo_orders.sql` (`platform_algo_orders`, `platform_algo_positions`) and DB repo methods (`insert_order` idempotent, `insert_position`, `close_position`, PnL aggregates, recent order keys, bot find/capital/delete).
- Wired into `POST /platform/algo/run-once`: runs reuse one `platform-master` bot per venue, load persisted portfolio/positions/PnL/cooldowns/idempotency keys, execute each symbol's master decision on the finest bar, and persist filled orders/positions/decision linkage. Dry-run (`persist=false`) executes in-memory without DB.
- Unit tests: `cargo test -p platform-algo` 19 passed (idempotency, risk blocks, PnL accounting, setup bracket, long/short exits, daily loss).
- Integration test added: `crates/api-gateway/tests/platform_algo_flow.rs` (analyze + run-once + bot reuse + dry-run; skips when no reachable DB).
- 2026-12-24: Migrations `0027_platform_algo_bot.sql` and `0028_platform_algo_orders.sql` applied on the server database (`applied=28 embedded=28`). Server binary still needs rebuild/deploy with the new crate/routes before DB-backed run-once is live.
- Pipeline test added: `crates/platform-algo/tests/pipeline.rs` (synthetic candles -> all slaves -> master -> paper executor -> stop exit), passing without DB.
