# Phase 1 - Contracts + DB Schema + Config Structs

Status: **IN PROGRESS** (core foundation implemented)

## Objective
Create the isolated foundation for the platform algo bot: contracts, DB tables, config, and repository wiring. No scheduler, no execution.

## Scope
- New crate/module for platform algo contracts.
- DB migration for platform bot/run/report/decision storage.
- DB repository functions.
- Config structs for ladder, universe, cadence, risk limits, slave enablement.

## Files
- [x] `crates/platform-algo/Cargo.toml`
- [x] `crates/platform-algo/src/lib.rs`
- [x] `crates/platform-algo/src/config.rs`
- [x] `crates/platform-algo/src/slave.rs`
- [x] `crates/platform-algo/src/master.rs` (contracts only)
- [x] `crates/db/migrations/0027_platform_algo_bot.sql`
- [x] `crates/db/src/platform_algo.rs`
- [x] `crates/db/src/lib.rs` (export module)
- [x] `Cargo.toml` workspace dependency entry added (`platform-algo`)

## Tasks
- [x] Define `SlaveDirection`, `SlaveReport`, `FrameFinding`, `MasterDecision`, `TradeDecision`.
- [x] Define `PlatformBotConfig` (mode, venue, ladder, universe, cadence_sec, risk limits, kill switch).
- [x] Define per-slave config (`SlaveSpec`: enabled, vote_eligible, timeout, kind/category).
- [x] Create migration `0027_platform_algo_bot.sql` (bot config, runs, slave reports, decisions).
- [x] Add DB repo: create/get/list bot config, create/finish/list runs, insert slave report, insert decision.
- [x] Ensure no changes to user bot semantics (`bots` table / bot_routes).
- [x] Add basic unit tests for contract shapes (`cargo test -p platform-algo`: 4 passed).
- [ ] Add DB integration test against real Postgres (optional before phase 2).

## Exit criteria
- Workspace compiles with new crate/migration/repo.
- Can persist a run + slave report + decision in isolation (test/local DB).
- No trading/execution behavior added.

## Notes / log
- 2026-12-24: Created `platform-algo` crate (contracts/config), migration `0027_platform_algo_bot.sql`, and `db::platform_algo` repo. `cargo check -p platform-algo -p db` and `cargo test -p platform-algo` passed.
