# Phase 6 - Live Mode (Gated)

Status: **IN PROGRESS (gated real-send path wired for Binance spot market; basic reconciliation added; production shadow validation still required before enabling real sends)**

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
- [x] Wire to existing trading-engine venue adapters + real order send path (Binance spot market order, guarded by gates; spot-short entries blocked; fail-closed on any uncertainty).
- [x] Enforce venue/mode gate checks (live enabled, arm active, expiry, notional cap, max orders/run, confirm token configured, dry-run/shadow gates).
- [x] Add live arm/disarm endpoints and kill-switch interaction remains enforced by existing risk/execution gates.
- [x] Idempotent client order IDs retained (`platform_algo_orders` unique bot+client_order_id); order schema extended with `execution_mode`/`venue_order_id`/`live_dry_run`/`venue_response`.
- [x] Manual "arm live" step + explicit confirmation token required (`/platform/algo/live/arm`).
- [x] Dry-run/live-shadow mode: live-mode run records blocked/shadow outcome (no paper fill, no venue send).
- [x] Exchange constraint guard before send (Binance exchangeInfo LOT_SIZE/MIN_NOTIONAL; qty rounded down; fail-closed).
- [x] Basic reconciliation endpoint (`POST /platform/algo/live/reconcile`) for live (non-shadow) orders via Binance adapter; falls back to per-order query, updates stored venue status/response, and applies minimal position sync on filled transitions.
- [x] Dry-run/live-shadow comparison report before full enable (`GET /platform/algo/live/shadow-report`).

## Exit criteria
- Live orders only when explicitly armed and all gates pass.
- Kill switch/reconciliation works.
- Complete audit trail for every live decision/order/fill.

## Notes / log
- Added fail-closed `LiveGateConfig`/`LiveArmState`/`evaluate_live_gates` in `platform-algo` with unit tests.
- Added migration 0029 (`platform_algo_live_arms` + live execution columns on `platform_algo_orders`).
- Added admin-only endpoints: `GET /platform/algo/live/status`, `POST /platform/algo/live/arm`, `POST /platform/algo/live/disarm`, `POST /platform/algo/live/reconcile`. Arm requires matching `PLATFORM_ALGO_LIVE_CONFIRM_TOKEN`.
- `run_once_inner` now respects bot `mode=live`: evaluates gates and returns shadow/blocked outcomes when not armed/dry-run. When all gates pass and dry-run is false, it sends a **Binance spot market order** via `trading-engine` adapter, with spot-short-entry blocked, idempotent client order id, and persisted venue response/order id.
- Reconciliation endpoint is basic but improved: openOrders lookup + per-order `queryOrder` fallback, status/response persistence, and minimal position sync on filled transitions (spot long entry/exit).
- Remaining before enabling real sends in production: shadow soak on prod config, verify Binance creds/permissions, validate partial fills/trade fees/balances (not fully ingested), add auto reconciliation/mismatch kill policy, run DB-backed integration test on server, then arm with tiny caps and `dry_run=false` only after explicit operator confirmation. 
