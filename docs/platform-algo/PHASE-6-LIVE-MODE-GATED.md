# Phase 6 - Live Mode (Gated)

Status: **IN PROGRESS (gated framework landed; real venue-send adapter still fail-closed/not wired)**

## Objective
Enable live execution for the platform algo bot using platform-owned venue credentials, behind strict gates.

## Scope
- Live mode only after paper stability.
- Platform-owned capital/account only.

## Files
- [x] `crates/platform-algo/src/live.rs` (gate config + evaluation + tests)
- [x] `crates/db/migrations/0029_platform_algo_live.sql`
- [x] `crates/api-gateway/src/platform_algo_routes.rs` (live arm/disarm/status + live gate handling)

## Tasks
- [x] Configure platform venue credential/gate source (env-gated, fail-closed; no user accounts).
- [ ] Wire to existing trading-engine venue adapters + real order send path (currently blocked with `adapter_not_wired` even when armed; shadow/dry-run only).
- [x] Enforce venue/mode gate checks (live enabled, arm active, expiry, notional cap, max orders/run, confirm token configured, dry-run/shadow gates).
- [x] Add live arm/disarm endpoints and kill-switch interaction remains enforced by existing risk/execution gates.
- [x] Idempotent client order IDs retained (`platform_algo_orders` unique bot+client_order_id); order schema extended with `execution_mode`/`venue_order_id`/`live_dry_run`/`venue_response`.
- [x] Manual "arm live" step + explicit confirmation token required (`/platform/algo/live/arm`).
- [x] Dry-run/live-shadow mode: live-mode run records blocked/shadow outcome (no paper fill, no venue send).
- [ ] Reconciliation loop for real venue orders/fills.
- [x] Dry-run/live-shadow comparison report before full enable (`GET /platform/algo/live/shadow-report`).

## Exit criteria
- Live orders only when explicitly armed and all gates pass.
- Kill switch/reconciliation works.
- Complete audit trail for every live decision/order/fill.

## Notes / log
- Added fail-closed `LiveGateConfig`/`LiveArmState`/`evaluate_live_gates` in `platform-algo` with unit tests.
- Added migration 0029 (`platform_algo_live_arms` + live execution columns on `platform_algo_orders`).
- Added admin-only endpoints: `GET /platform/algo/live/status`, `POST /platform/algo/live/arm`, `POST /platform/algo/live/disarm`. Arm requires matching `PLATFORM_ALGO_LIVE_CONFIRM_TOKEN`.
- `run_once_inner` now respects bot `mode=live`: evaluates gates and returns shadow/blocked outcomes; no paper fills and no real venue send are performed. Real send remains explicitly fail-closed (`adapter_not_wired`) until a vetted adapter path is wired.
- Remaining before enabling real sends: map platform order intents to trading-engine `BinanceRest` adapter with venue health/capability checks, persist venue order ids/responses, reconciliation, and an operator dry-run/shadow comparison report on production config. 
