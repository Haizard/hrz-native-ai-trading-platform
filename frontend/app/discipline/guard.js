/* Discipline Guard dashboard: user-configurable, hard-enforced daily limits. */
(function () {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const TOKEN_KEY = "atp.token";
  const token = () => localStorage.getItem(TOKEN_KEY) || "";
  let entitled = false;
  let resetHour = 0;
  let clockTimer = 0;

  async function call(path, options = {}) {
    const headers = Object.assign({ "content-type": "application/json" }, options.headers || {});
    if (token()) headers.authorization = "Bearer " + token();
    const response = await fetch(path, Object.assign({}, options, { headers }));
    const text = await response.text();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch (_) { body = null; }
    if (!response.ok) {
      const message = (body && body.error && body.error.message) || `Request failed (${response.status})`;
      const err = new Error(message);
      err.status = response.status;
      err.code = body && body.error && body.error.code;
      throw err;
    }
    return body;
  }

  function setBadge(text, cls) {
    const b = $("dgBadge");
    b.textContent = text;
    b.className = "dg-badge" + (cls ? " " + cls : "");
  }

  function clampPct(used, limit) {
    if (!(limit > 0)) return 0;
    return Math.max(0, Math.min(100, (used / limit) * 100));
  }

  function meterState(pct, failed) {
    if (failed) return "fail";
    if (pct >= 67) return "warn";
    return "ok";
  }

  function setMeter(prefix, used, limit, pct, failed) {
    const meter = $(prefix + "Meter");
    if (meter) meter.dataset.state = meterState(pct, failed);
    const fill = $(prefix + "Fill");
    if (fill) fill.style.width = pct.toFixed(1) + "%";
    const pctEl = $(prefix + "Pct");
    if (pctEl) pctEl.textContent = Math.round(pct) + "%";
  }

  function setRule(id, state, detail) {
    const row = $(id);
    if (!row) return;
    row.dataset.state = state;
    const label = row.querySelector(".dg-ruleState");
    if (label) label.textContent = state === "pass" ? "PASS" : state === "warn" ? "AT RISK" : state === "off" ? "OFF" : "FAILED";
    if (detail) {
      const small = row.querySelector("small");
      if (small) small.textContent = detail;
    }
  }

  function startClock() {
    const tick = () => {
      const now = new Date();
      const next = new Date(Date.UTC(
        now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate(), resetHour, 0, 0
      ));
      if (next.getTime() <= now.getTime()) next.setUTCDate(next.getUTCDate() + 1);
      const diff = Math.max(0, next.getTime() - now.getTime());
      const h = Math.floor(diff / 3600000);
      const m = Math.floor((diff % 3600000) / 60000);
      const s = Math.floor((diff % 60000) / 1000);
      const pad = (n) => String(n).padStart(2, "0");
      const countdown = $("dgResetCountdown");
      if (countdown) countdown.textContent = `${pad(h)}:${pad(m)}:${pad(s)}`;
      const meta = $("dgResetMeta");
      if (meta) meta.textContent = `Resets at ${pad(resetHour)}:00 UTC`;
    };
    tick();
    if (!clockTimer) clockTimer = setInterval(tick, 1000);
  }

  function renderState(data) {
    const cfg = data.config;
    const state = data.state;
    $("dgEnabled").checked = Boolean(cfg && cfg.enabled);
    if (cfg) {
      $("dgMaxLoss").value = cfg.daily_max_loss_r;
      $("dgMaxTrades").value = cfg.max_trades_per_day;
      $("dgConsecLoss").value = cfg.max_consecutive_losses;
      $("dgPanicWin").value = cfg.panic_window_sec;
      $("dgPanicMax").value = cfg.panic_max_trades;
      $("dgCooldown").value = cfg.cooldown_sec;
      $("dgResetHour").value = cfg.daily_reset_utc_hour;
      $("dgResetNote").textContent = `Daily reset at ${String(cfg.daily_reset_utc_hour).padStart(2, "0")}:00 UTC. Breaches unlock automatically at the next reset; there is no manual override.`;
    }
    resetHour = cfg ? cfg.daily_reset_utc_hour : 0;
    startClock();

    const enabled = Boolean(cfg && cfg.enabled);
    const breached = Boolean(state && state.breached);

    setBadge(
      !entitled ? "Paid plan required" : enabled ? (breached ? "LOCKED" : "GUARD ACTIVE") : "Guard off",
      !entitled ? "off" : enabled ? (breached ? "off" : "on") : ""
    );
    $("dgUpgrade").hidden = entitled;
    $("dgGrid").hidden = !entitled;

    const statusText = $("dgStatusText");
    const statusDot = $("dgStatusDot");
    if (statusText) {
      statusText.textContent = !enabled
        ? "Guard is off — no rules are enforced"
        : breached
          ? "Trading is locked until the next daily reset"
          : "Protected — rules are enforced on every bot";
    }
    if (statusDot) statusDot.dataset.state = !enabled ? "off" : breached ? "fail" : "ok";

    $("dgDay").textContent = state && state.day_key ? state.day_key : "—";
    const realized = state ? Number(state.realized_r) : 0;
    const trades = state ? Number(state.trade_count) : 0;
    const consec = state ? Number(state.consecutive_losses) : 0;
    const maxLoss = cfg ? Number(cfg.daily_max_loss_r) : 3;
    const maxTrades = cfg ? Number(cfg.max_trades_per_day) : 8;
    const maxConsec = cfg ? Number(cfg.max_consecutive_losses) : 3;

    $("dgRealized").textContent = `${realized >= 0 ? "+" : ""}${realized.toFixed(2)}R`;
    $("dgRealized").className = realized < 0 ? "bad" : "good";
    $("dgTrades").textContent = String(trades);
    $("dgConsec").textContent = String(consec);
    $("dgLocked").textContent = breached ? "YES" : "NO";
    $("dgLocked").className = breached ? "bad" : "good";

    // Daily loss budget.
    const lossUsed = Math.max(0, -realized);
    const lossPct = clampPct(lossUsed, maxLoss);
    const lossFailed = lossUsed >= maxLoss;
    $("dgLossUsed").textContent = `${lossUsed.toFixed(2)}R`;
    $("dgLossLimit").textContent = `${maxLoss.toFixed(2)}R`;
    setMeter("dgLoss", lossUsed, maxLoss, lossPct, lossFailed);
    $("dgLossRemaining").textContent = lossFailed
      ? "Daily loss limit reached"
      : `${(maxLoss - lossUsed).toFixed(2)}R loss room left`;

    // Trade budget.
    const tradesPct = clampPct(trades, maxTrades);
    const tradesFailed = trades >= maxTrades;
    $("dgTradesUsed").textContent = String(trades);
    $("dgTradesLimit").textContent = String(maxTrades);
    setMeter("dgTrades", trades, maxTrades, tradesPct, tradesFailed);
    $("dgTradesRemaining").textContent = tradesFailed
      ? "Daily trade limit reached"
      : `${maxTrades - trades} trade${maxTrades - trades === 1 ? "" : "s"} left`;

    // Consecutive loss budget.
    const consecPct = clampPct(consec, maxConsec);
    const consecFailed = consec >= maxConsec;
    $("dgConsecUsed").textContent = String(consec);
    $("dgConsecLimit").textContent = String(maxConsec);
    setMeter("dgConsec", consec, maxConsec, consecPct, consecFailed);
    $("dgConsecRemaining").textContent = consecFailed
      ? "Loss-streak limit reached"
      : `${maxConsec - consec} more loss${maxConsec - consec === 1 ? "" : "es"} before lock`;

    // Rule checklist.
    const active = enabled;
    setRule("dgRuleLoss", !active ? "off" : lossFailed ? "fail" : lossPct >= 67 ? "warn" : "pass",
      `${lossUsed.toFixed(2)}R of ${maxLoss.toFixed(2)}R used`);
    setRule("dgRuleTrades", !active ? "off" : tradesFailed ? "fail" : tradesPct >= 67 ? "warn" : "pass",
      `${trades} of ${maxTrades} trades used`);
    setRule("dgRuleConsec", !active ? "off" : consecFailed ? "fail" : consecPct >= 67 ? "warn" : "pass",
      `${consec} of ${maxConsec} losses reached`);
    if (cfg) {
      const panicDetail = $("dgRulePanicDetail");
      if (panicDetail) {
        panicDetail.textContent = `${cfg.panic_max_trades} trades inside ${cfg.panic_window_sec}s triggers a lock`;
      }
    }
    setRule("dgRulePanic", !active ? "off" : breached && state.breach_code === "PANIC_TRADING" ? "fail" : "pass",
      null);

    if (state && state.breach_reason) {
      $("dgReason").textContent = state.breach_reason;
      $("dgReason").hidden = false;
    } else {
      $("dgReason").hidden = true;
    }

    const events = Array.isArray(data.events) ? data.events : [];
    const countEl = $("dgEventCount");
    if (countEl) countEl.textContent = `${events.length} event${events.length === 1 ? "" : "s"}`;
    const box = $("dgEvents");
    box.replaceChildren();
    if (!events.length) {
      const p = document.createElement("div");
      p.className = "dg-eventsEmpty";
      p.textContent = "No guard events yet.";
      box.append(p);
      return;
    }
    const table = document.createElement("table");
    table.className = "dg-table";
    table.innerHTML = "<thead><tr><th>Time</th><th>Event</th><th>Detail</th></tr></thead><tbody></tbody>";
    const tbody = table.querySelector("tbody");
    for (const ev of events) {
      const tr = document.createElement("tr");
      const kind = ev.event_type || ev.breach_code || "event";
      tr.innerHTML = `<td class="t"></td><td><span class="dg-pill"></span></td><td class="m"></td>`;
      tr.querySelector(".t").textContent = (ev.created_at || "").replace("T", " ").slice(0, 19) + "Z";
      const pill = tr.querySelector(".dg-pill");
      pill.textContent = kind;
      pill.classList.add(kind);
      tr.querySelector(".m").textContent = ev.reason || "";
      tbody.append(tr);
    }
    box.append(table);
  }

  async function refresh() {
    if (!token()) {
      setBadge("Sign in required", "off");
      $("dgUpgrade").hidden = false;
      return;
    }
    try {
      const data = await call("/discipline-guard/status");
      entitled = Boolean(data.entitled);
      renderState(data);
    } catch (err) {
      if (err.status === 401) {
        setBadge("Sign in required", "off");
        $("dgUpgrade").hidden = true;
        $("dgGrid").hidden = true;
      } else if (err.status === 402) {
        entitled = false;
        setBadge("Paid plan required", "off");
        $("dgUpgrade").hidden = false;
        $("dgGrid").hidden = true;
      } else {
        setBadge("Unavailable", "off");
      }
      if (err.status !== 402) {
        $("dgError").textContent = err.message;
        $("dgError").hidden = false;
      }
    }
  }

  $("dgForm").addEventListener("submit", async (event) => {
    event.preventDefault();
    $("dgError").hidden = true;
    $("dgSave").disabled = true;
    try {
      await call("/discipline-guard/config", {
        method: "PUT",
        body: JSON.stringify({
          enabled: $("dgEnabled").checked,
          daily_max_loss_r: Number($("dgMaxLoss").value),
          max_trades_per_day: Number($("dgMaxTrades").value),
          max_consecutive_losses: Number($("dgConsecLoss").value),
          panic_window_sec: Number($("dgPanicWin").value),
          panic_max_trades: Number($("dgPanicMax").value),
          cooldown_sec: Number($("dgCooldown").value),
          daily_reset_utc_hour: Number($("dgResetHour").value),
        }),
      });
      await refresh();
    } catch (err) {
      $("dgError").textContent = err.message;
      $("dgError").hidden = false;
    } finally {
      $("dgSave").disabled = false;
    }
  });

  $("dgRefresh").addEventListener("click", refresh);
  startClock();
  refresh();
})();
