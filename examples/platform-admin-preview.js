// Local preview server for the platform-admin page.
// It serves the real frontend/app/platform-admin.html plus a small mock layer
// that answers the /platform/algo/* routes, so the real page can be viewed in
// a browser without the gateway or an operator login.
//
// Usage: node examples/platform-admin-preview.js [port]

const http = require("http");
const fs = require("fs");
const path = require("path");

const ROOT = process.cwd();
const APP = path.join(ROOT, "frontend", "app");

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
};

const MOCK = `
<script>
(function () {
  try { localStorage.setItem("atp.token", "preview"); } catch (_) {}
  const now = Date.UTC(2026, 11, 26, 8, 55) * 1e6;
  const day = (d) => Date.UTC(2026, 11, d, 8, 55) * 1e6;
  const status = {
    bots: [{
      bot: {
        id: "preview-bot",
        name: "platform-master",
        venue: "binance",
        mode: "paper",
        status: "active",
        kill_switch: false,
        cadence_sec: 60,
        symbol_universe: ["BTCUSDT", "ETHUSDT", "SOLUSDT"],
        ladder: ["5m", "15m", "1h"],
        capital: 50000
      }
    }],
    scheduler_enabled: true,
    run_active: false
  };
  const perf = {
    generated_at_ns: now,
    scheduler_enabled: true,
    run_active: false,
    live_dry_run: false,
    bot: status.bots[0].bot,
    latest_run: { status: "ok", started_at: now },
    kpis: {
      capital: 50000, realized_pnl: 312.4, realized_pnl_today: 152.4,
      realized_pnl_7d: 312.4, realized_pnl_30d: 312.4, fees_paid: 84.2,
      return_pct: 0.62, win_rate_pct: 64.3, winning_trades: 9, losing_trades: 5,
      closed_trades: 14, profit_factor: 1.42, gross_profit: 1040, gross_loss: 727.6,
      max_drawdown: 220, max_drawdown_pct: 0.44, current_streak: 2,
      max_win_streak: 4, max_loss_streak: 2, expectancy: 22.3,
      open_positions: 2, open_exposure: 28145, best_trade: 135, worst_trade: -60
    },
    equity_curve: [
      { equity: 50000, closed_at: day(1) },
      { equity: 50120, closed_at: day(4) },
      { equity: 49880, closed_at: day(8) },
      { equity: 50180, closed_at: day(12) },
      { equity: 50312.4, closed_at: day(18) },
      { equity: 50240, closed_at: day(22) },
      { equity: 50312.4, closed_at: day(26) }
    ],
    daily_pnl: [
      { day: "2026-12-20", pnl: 120, trades: 3, wins: 2 },
      { day: "2026-12-21", pnl: -40, trades: 2, wins: 1 },
      { day: "2026-12-22", pnl: 80, trades: 3, wins: 2 },
      { day: "2026-12-23", pnl: 0, trades: 0, wins: 0 },
      { day: "2026-12-24", pnl: -60, trades: 2, wins: 1 },
      { day: "2026-12-25", pnl: 60, trades: 2, wins: 1 },
      { day: "2026-12-26", pnl: 152.4, trades: 4, wins: 3 }
    ],
    open_positions: [
      { symbol: "BTCUSDT", side: "long", quantity: 0.25, entry_price: 64180, stop_loss: 63940, take_profit: 64720, opened_at: now },
      { symbol: "ETHUSDT", side: "short", quantity: 5, entry_price: 2420, stop_loss: 2450, take_profit: 2380, opened_at: day(26) }
    ],
    symbol_performance: [
      { symbol: "BTCUSDT", trades: 11, win_rate_pct: 64.3, pnl: 337.2, gross_profit: 1040, gross_loss: 702.8 },
      { symbol: "ETHUSDT", trades: 3, win_rate_pct: 66.7, pnl: -24.8, gross_profit: 120, gross_loss: 144.8 }
    ],
    exit_reasons: [
      { reason: "target_hit", count: 6, pnl: 210 },
      { reason: "stop_loss", count: 5, pnl: -180 },
      { reason: "time_exit", count: 3, pnl: 18.4 }
    ],
    closed_positions: [
      { closed_at: now, symbol: "BTCUSDT", side: "long", entry_price: 64180, exit_price: 64720, realized_pnl: 135, exit_reason: "target_hit" },
      { closed_at: day(25), symbol: "ETHUSDT", side: "short", entry_price: 2420, exit_price: 2450, realized_pnl: -24.8, exit_reason: "stop_loss" },
      { closed_at: day(24), symbol: "SOLUSDT", side: "long", entry_price: 98.4, exit_price: 101.2, realized_pnl: 42, exit_reason: "target_hit" }
    ],
    decisions: {
      sampled: 40,
      decision_breakdown: { BUY: 9, SELL: 5, WAIT: 24, NO_TRADE: 2 },
      reason_breakdown: {
        liquidity_sweep_detected: 12,
        delta_imbalance: 9,
        structure_change: 8,
        insufficient_confidence: 6
      },
      recent: [
        { created_at: now, symbol: "BTCUSDT", decision: "BUY", score: 0.612, confidence: 0.78,
          used_sources: ["5m", "15m", "1h"],
          explanation: { ensemble: ["prior low swept and reclaimed", "positive delta", "higher-low structure"] } },
        { created_at: day(24), symbol: "ETHUSDT", decision: "WAIT", score: 0.214, confidence: 0.41,
          used_sources: ["5m", "15m"], explanation: { ensemble: ["inside range", "no sweep"] } }
      ]
    },
    slaves: [
      { slave_id: "slave-01", reports: 1240, vote_eligible_reports: 1140, vetoes: 3, unavailable_reports: 12, avg_confidence: 0.81, last_seen_ns: now },
      { slave_id: "slave-02", reports: 1200, vote_eligible_reports: 1090, vetoes: 7, unavailable_reports: 30, avg_confidence: 0.74, last_seen_ns: day(26) }
    ],
    runs: {
      sampled: 18, ok: 15, error: 0, running: 1, avg_duration_ms: 412,
      recent: [
        { started_at: now, status: "ok", symbols_scanned: 3, decisions_count: 40, finished_at: now + 412e6, error: "" },
        { started_at: day(25), status: "ok", symbols_scanned: 3, decisions_count: 38, finished_at: day(25) + 398e6, error: "" }
      ]
    },
    orders: {
      sampled: 40, by_status: { filled: 36, pending: 4 }, by_mode: { paper: 40 },
      recent: [
        { filled_at: now, symbol: "BTCUSDT", action: "buy", side: "buy", quantity: 0.25, price: 64180, notional: 16045, status: "filled", execution_mode: "paper", reason: "signal: liquidity_sweep" },
        { filled_at: day(25), symbol: "ETHUSDT", action: "sell", side: "sell", quantity: 5, price: 2420, notional: 12100, status: "filled", execution_mode: "paper", reason: "signal: mean_reversion" }
      ]
    }
  };
  const response = (body) => Promise.resolve(new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" }
  }));
  // Edge search job mock: advances with wall-clock time through the phases.
  let searchJob = null;
  const searchResult = {
    ok: true, bot_id: "preview-bot", evaluated: 18,
    best: {
      name: "all_thr_0.65", objective_score: -1.7, train_objective_score: -1.34, holdout_objective_score: -1.55,
      net_return_pct: -0.27, max_drawdown_pct: 0.65, win_rate_pct: 30.4, trades: 23,
      fusion: { threshold: 0.65, min_voting_sources: 3, quorum: { model: 1, concept: 0, orderflow: 0 }, require_ltf_trigger: true, min_ltf_trigger_strength: 0.15, weights: { model: 1, concept: 0.9, setup: 0.8, orderflow: 1.1 } },
      execution: { capital: 10000, execution: { default_stop_pct: 1, default_target_pct: 2, fee_bps: 8, slippage_bps: 5 }, risk: { max_daily_loss_pct: 2, max_open_positions: 3, max_position_pct: 5, require_data_quality: true, symbol_cooldown_sec: 300 } },
      slave_ids: ["structure", "hidden_state", "bayesian", "heatmap_confluence", "concept_smc_structure", "concept_smc_zones", "concept_candles_reversal", "concept_indicators", "concept_order_flow", "orderflow_vpin"]
    },
    top: [
      { name: "all_thr_0.65", objective: -1.7, net_return_pct: -0.27, max_dd_pct: 0.65, win_rate_pct: 30.4, trades: 23, train_obj: -1.34, holdout_obj: -1.55, slaves: 26 },
      { name: "models_only", objective: -2.06, net_return_pct: -0.28, max_dd_pct: 0.65, win_rate_pct: 23.5, trades: 17, train_obj: -1.51, holdout_obj: -2.22, slaves: 10 },
      { name: "model_orderflow", objective: -2.06, net_return_pct: -0.28, max_dd_pct: 0.65, win_rate_pct: 23.5, trades: 17, train_obj: -1.51, holdout_obj: -2.22, slaves: 15 },
      { name: "all_thr_0.5", objective: -2.13, net_return_pct: -0.41, max_dd_pct: 0.78, win_rate_pct: 26.7, trades: 30, train_obj: -2.0, holdout_obj: -1.11, slaves: 26 },
      { name: "concepts_only", objective: -2.5, net_return_pct: 0, max_dd_pct: 0, win_rate_pct: 0, trades: 0, train_obj: -2.5, holdout_obj: -2.5, slaves: 16 }
    ],
    warnings: []
  };
  function searchState() {
    if (!searchJob) return { ok: false, status: "not_found" };
    const t = (Date.now() - searchJob.started) / 1000;
    if (searchJob.cancelled) return { ok: false, job_id: searchJob.id, status: "cancelled", phase: "cancelled", done: 0, total: 0 };
    if (t < 0.5) return { ok: false, job_id: searchJob.id, status: "running", phase: "loading_candles", done: 0, total: 0 };
    if (t < 2.5) return { ok: false, job_id: searchJob.id, status: "running", phase: "preparing_reports", done: Math.round(((t - 0.5) / 2) * 112), total: 112 };
    if (t < 4.5) return { ok: false, job_id: searchJob.id, status: "running", phase: "evaluating_candidates", done: Math.round(((t - 2.5) / 2) * 18), total: 18 };
    return { ok: true, job_id: searchJob.id, status: "ok", phase: "done", done: 18, total: 18, result: searchResult };
  }
  window.fetch = function (url, opts) {
    const u = String(url);
    if (u.indexOf("/platform/algo/status") === 0) return response(status);
    if (u.indexOf("/platform/algo/performance") === 0) return response(perf);
    if (u.indexOf("/platform/algo/backtest/search") === 0) {
      const method = (opts && opts.method) || "GET";
      if (method === "POST" && u.endsWith("/search")) {
        searchJob = { id: "preview-job", started: Date.now(), cancelled: false };
        return response({ ok: true, job_id: searchJob.id, status: "running" });
      }
      if (method === "POST" && u.endsWith("/cancel")) {
        if (searchJob) searchJob.cancelled = true;
        return response({ ok: false, status: "cancelled" });
      }
      return response(searchState());
    }
    return response({ ok: true });
  };
  // Preview helpers: ?tab=trades opens a tab, ?details=1 opens the Bot details drawer,
  // ?edge=1 opens System and runs the edge search.
  const params = new URLSearchParams(location.search);
  if (params.get("edge")) {
    setTimeout(function () {
      const tab = document.querySelector('.pa-tab[data-tab="system"]');
      if (tab) tab.click();
      const btn = document.getElementById("paRunSearch");
      if (btn) btn.click();
    }, 400);
  }
  if (params.get("tab")) {
    setTimeout(function () {
      const btn = document.querySelector('.pa-tab[data-tab="' + params.get("tab") + '"]');
      if (btn) btn.click();
    }, 400);
  }
  if (params.get("details")) {
    setTimeout(function () {
      const btn = document.getElementById("paDetailsBtn");
      if (btn) btn.click();
    }, 500);
  }
})();
</script>
`;

const server = http.createServer((req, res) => {
  const url = new URL(req.url, "http://x");
  const raw = url.pathname;

  let file = null;
  if (raw === "/" || raw === "/platform-admin" || raw === "/platform-admin/" ||
      raw === "/platform-admin-preview" || raw === "/platform-admin-preview/") {
    file = path.join(APP, "platform-admin.html");
  } else if (raw.startsWith("/assets/")) {
    const stripped = raw.replace(/^\/assets\//, "/");
    const candidate = path.join(APP, stripped);
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) file = candidate;
  }

  if (!file || !fs.existsSync(file)) {
    res.writeHead(404);
    res.end("not found");
    return;
  }

  if (file.endsWith("platform-admin.html")) {
    let html = fs.readFileSync(file, "utf8");
    html = html.replace(
      '<script src="/assets/admin/performance.js"></script>',
      MOCK + '\n  <script src="/assets/admin/performance.js"></script>'
    );
    res.writeHead(200, { "content-type": MIME[".html"], "cache-control": "no-store" });
    res.end(html);
    return;
  }

  res.writeHead(200, {
    "content-type": MIME[path.extname(file)] || "application/octet-stream",
    "cache-control": "no-store",
  });
  fs.createReadStream(file).pipe(res);
});

const PORT = Number(process.env.PORT) || Number(process.argv[2]) || 3007;
server.listen(PORT, () => {
  console.log(`platform-admin preview: http://127.0.0.1:${PORT}/platform-admin`);
});
