# Phase 5 - Scheduler + Symbol Universe + Ops API

Status: **IMPLEMENTED** (server deploy + live route verification pending)

## Objective
Run the platform algo bot on a 5-minute schedule over a configured symbol universe, with operator controls.

## Scope
- Scheduler loop, symbol universe config, admin/ops endpoints.
- Paper mode default.

## Files
- [x] `crates/api-gateway/src/platform_algo_routes.rs` (scheduler loop + ops API; tiny crate, no separate `scheduler.rs`/`universe.rs` split)
- [x] `crates/db/src/platform_algo.rs` (status/kill-switch/config update, decision listing, slave health)
- [x] `crates/api-gateway/src/main.rs` / `lib.rs` wiring (`AppState.platform_algo`)

## Tasks
- [x] 5-minute tick scheduler (env-driven, disabled by default; reads persisted bot cadence/symbols/ladder with env fallback).
- [x] Load configured watchlist/universe (persisted `platform-master` bot row, fallback env `PLATFORM_ALGO_SYMBOLS`).
- [x] For each symbol: load multiscale observation, run slaves, fuse, execute paper order/SL-TP management.
- [x] Persist run status/counts/errors (`platform_algo_*` tables via db repo).
- [x] Run-once endpoint: `POST /platform/algo/run-once`.
- [x] Analysis endpoint: `GET /platform/algo/analyze?symbol=BTCUSDT&...`.
- [x] Admin routes: `GET /platform/algo/status`, `GET/PUT /platform/algo/config`, `GET /platform/algo/runs|decisions|orders|positions|slaves/health`, `POST /platform/algo/kill-switch|pause|resume`.
- [x] AuthZ: platform admin only via static bearer token (`PLATFORM_ALGO_ADMIN_TOKEN`) and/or session JWT email allowlist (`PLATFORM_ALGO_ADMIN_EMAILS`). Fail-closed: 503 when unconfigured, 401 missing/invalid bearer, 403 valid non-operator JWT. Every `/platform/algo/*` route requires `PlatformAdmin`.
- [x] Rate/concurrency limits per run: single-flight lock (`409 RUN_IN_PROGRESS`, scheduler skips overlapping tick) and per-run symbol cap (`PLATFORM_ALGO_MAX_SYMBOLS`, default 50, `400 TOO_MANY_SYMBOLS`).
- [x] Integration test for one scheduled run with fixture data (`platform_algo_ops_routes_controls_and_scheduler_cycle`, plus auth-denial test; DB-backed, runs on server where Postgres is reachable).

## Env vars
- `PLATFORM_ALGO_ENABLED` (default false) - spawn background scheduler.
- `PLATFORM_ALGO_VENUE` (default `binance`), `PLATFORM_ALGO_SYMBOLS`, `PLATFORM_ALGO_LADDER`, `PLATFORM_ALGO_CADENCE_SEC` - bootstrap defaults when no persisted bot row exists.
- `PLATFORM_ALGO_ADMIN_TOKEN` / `PLATFORM_ALGO_ADMIN_EMAILS` - admin authZ (at least one required; otherwise platform routes return 503).
- `PLATFORM_ALGO_MAX_SYMBOLS` (default 50) - per-run universe cap.
- `PLATFORM_ALGO_PAPER_CAPITAL`, `PLATFORM_ALGO_FEE_BPS`, `PLATFORM_ALGO_SLIPPAGE_BPS` - paper execution defaults.

## Ops control semantics
- `kill-switch {enabled:true}` (default) => `kill_switch=true`, status `killed`.
- `kill-switch {enabled:false}` => clears kill switch; `killed` moves to `paused` (never auto-resumes trading).
- `pause` => status `paused` (keeps existing kill switch flag).
- `resume` => clears kill switch and sets status `active`.

## Exit criteria
- Bot runs every 5 minutes in paper mode.
- Operator can inspect runs/decisions and pause/kill.
- Failures are isolated per symbol/slave.

## Notes / log
- 2026-12-24: Added `GET /platform/algo/analyze` and `POST /platform/algo/run-once` (persists bot/run/slave reports/decisions when DB configured). Added env-driven scheduler spawn (`PLATFORM_ALGO_ENABLED`, `PLATFORM_ALGO_SYMBOLS`, `PLATFORM_ALGO_LADDER`, `PLATFORM_ALGO_CADENCE_SEC`, `PLATFORM_ALGO_VENUE`), disabled by default.
- 2026-12-24: Run-once now reuses one `platform-master` bot per venue, executes paper decisions via Phase 4 executor, persists orders/positions, and honors kill switch/status/risk limits from the bot row. Paper capital env: `PLATFORM_ALGO_PAPER_CAPITAL` (default 10000); fees/slippage env: `PLATFORM_ALGO_FEE_BPS`, `PLATFORM_ALGO_SLIPPAGE_BPS`.
- 2026-12-24: Added admin authZ, full ops/audit routes, runtime single-flight guard, symbol cap, persisted-config scheduler, legacy ladder alias parsing, and DB-backed integration tests for auth denial, config update/validation, audit views, pause/kill/resume, overlap 409, scheduler tick, and max-symbol limit.
- Server deploy note: routes returned 404 on production until `/opt/quantera` is pulled to a build containing Phase 5 and the gateway restarted; verify `/platform/algo/status` with admin bearer after deploy.

