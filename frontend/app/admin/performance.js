/* Platform bot performance dashboard (operator-only).
   Every number on this page is read from /platform/algo/* which enforces
   PlatformAdmin on the server (fail-closed: 401/403/503). */
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const TOKEN_KEY = "atp.token";
  const BOT_KEY = "pa.botId";
  const token = () => localStorage.getItem(TOKEN_KEY) || "";
  const state = {
    bots: [],
    activeBotId: null,
    data: null,
    loading: false,
    deriv: {
      botId: null,
      loading: false,
      loaded: false,
      configured: false,
      accounts: [],
      message: "",
      symbols: [],
      symbolsLoaded: false,
    },
  };

  const DEFAULT_GATE_NOTE =
    "This dashboard is restricted to platform operators. Sign in with an operator account to view the platform bot's performance.";

  // --- DOM helpers ---------------------------------------------------------

  function make(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function svgEl(tag, attrs) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const key of Object.keys(attrs || {})) node.setAttribute(key, String(attrs[key]));
    return node;
  }

  function cell(text, className) {
    return make("td", className || "", text === undefined || text === null ? "" : text);
  }

  function pill(text, className) {
    const node = make("span", "pa-pill " + (className || ""));
    node.textContent = String(text);
    node.classList.add(pillClass(text));
    return node;
  }

  function pillClass(text) {
    return String(text || "")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "_")
      .replace(/^_+|_+$/g, "");
  }

  function empty(text) {
    return make("div", "pa-empty", text);
  }

  function renderTable(container, columns, rows, emptyText, rowFn, limit) {
    container.replaceChildren();
    const list = Array.isArray(rows) ? rows : [];
    if (!list.length) {
      container.append(empty(emptyText));
      return;
    }
    const table = make("table", "pa-table");
    const thead = document.createElement("thead");
    const headRow = document.createElement("tr");
    for (const col of columns) {
      const label = typeof col === "string" ? col : col.label;
      const th = make("th", typeof col === "string" ? "" : col.cls || "", label);
      headRow.append(th);
    }
    thead.append(headRow);
    table.append(thead);
    const tbody = document.createElement("tbody");
    const sliced = limit ? list.slice(0, limit) : list;
    for (const row of sliced) {
      const tr = document.createElement("tr");
      rowFn(row, tr);
      tbody.append(tr);
    }
    table.append(tbody);
    container.append(table);
  }

  // --- Formatting ----------------------------------------------------------

  function num(v, fallback) {
    const n = Number(v);
    return Number.isFinite(n) ? n : (fallback || 0);
  }

  function money(v, signed) {
    const n = num(v, 0);
    const abs = Math.abs(n).toLocaleString("en-US", {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    });
    const sign = n < 0 ? "-" : signed && n > 0 ? "+" : "";
    return `${sign}$${abs}`;
  }

  function plainMoney(v) {
    return money(v, false);
  }

  function compactMoney(v) {
    const n = num(v, 0);
    const abs = Math.abs(n);
    const sign = n < 0 ? "-" : "";
    if (abs >= 1e6) return `${sign}$${(abs / 1e6).toFixed(2)}M`;
    if (abs >= 1e3) return `${sign}$${(abs / 1e3).toFixed(2)}k`;
    return `${sign}$${abs.toFixed(2)}`;
  }

  function pct(v, signed) {
    const n = num(v, 0);
    const sign = signed && n > 0 ? "+" : "";
    return `${sign}${n.toFixed(2)}%`;
  }

  function price(v) {
    if (v === null || v === undefined || v === "") return "-";
    const n = Number(v);
    if (!Number.isFinite(n)) return "-";
    const abs = Math.abs(n);
    const digits = abs >= 1000 ? 2 : abs >= 1 ? 4 : 6;
    return n.toLocaleString("en-US", {
      minimumFractionDigits: 2,
      maximumFractionDigits: digits,
    });
  }

  function qty(v) {
    if (v === null || v === undefined || v === "") return "-";
    const n = Number(v);
    if (!Number.isFinite(n)) return "-";
    return n.toLocaleString("en-US", { minimumFractionDigits: 0, maximumFractionDigits: 6 });
  }

  function pad2(n) {
    return String(n).padStart(2, "0");
  }

  function fmtTime(ns) {
    if (!ns) return "-";
    const d = new Date(num(ns, 0) / 1e6);
    if (Number.isNaN(d.getTime())) return "-";
    return `${d.getUTCFullYear()}-${pad2(d.getUTCMonth() + 1)}-${pad2(d.getUTCDate())} ${pad2(
      d.getUTCHours()
    )}:${pad2(d.getUTCMinutes())} UTC`;
  }

  function fmtShortTime(ns) {
    if (!ns) return "-";
    const d = new Date(num(ns, 0) / 1e6);
    if (Number.isNaN(d.getTime())) return "-";
    return `${pad2(d.getUTCMonth() + 1)}-${pad2(d.getUTCDate())} ${pad2(d.getUTCHours())}:${pad2(
      d.getUTCMinutes()
    )}`;
  }

  function pnlClass(v) {
    const n = num(v, 0);
    return n > 0 ? "up" : n < 0 ? "down" : "";
  }

  // --- API -----------------------------------------------------------------

  async function call(path, options = {}) {
    const headers = Object.assign({ "content-type": "application/json" }, options.headers || {});
    if (token() && !options.skipAuth) headers.authorization = "Bearer " + token();
    const init = Object.assign({}, options, { headers });
    delete init.skipAuth;
    const response = await fetch(path, init);
    const text = await response.text();
    let body = null;
    try {
      body = text ? JSON.parse(text) : null;
    } catch (_) {
      body = null;
    }
    if (!response.ok) {
      const error = body && body.error;
      const message =
        (error && (error.message || error.code)) ||
        (typeof error === "string" ? error : null) ||
        `Request failed (${response.status})`;
      const err = new Error(message);
      err.status = response.status;
      err.code = error && error.code;
      throw err;
    }
    return body;
  }

  // --- Gate -----------------------------------------------------------------

  function setBadge(text, cls) {
    const b = $("paBadge");
    b.textContent = text;
    b.className = "pa-badge" + (cls ? " " + cls : "");
  }

  function showGate(title, note, withSwitch) {
    $("paGate").hidden = false;
    $("paContent").hidden = true;
    $("paRefresh").hidden = true;
    $("paGateTitle").textContent = title;
    $("paGateNote").textContent = note;
    $("paSwitch").hidden = !withSwitch;
    $("paLoginForm").hidden = false;
    $("paLoginError").hidden = true;
  }

  function showContent() {
    $("paGate").hidden = true;
    $("paContent").hidden = false;
    $("paRefresh").hidden = false;
  }

  function handleAccessError(err) {
    if (err.status === 401) {
      setBadge("Sign in required", "off");
      showGate(
        "Session expired or sign in required",
        "Your session is missing, expired or invalid. Sign in with your platform operator account.",
        Boolean(token())
      );
    } else if (err.status === 403) {
      setBadge("Admin only", "off");
      showGate(
        "Admin access required",
        "This dashboard is restricted to platform operators. The signed-in account is not on the operator allowlist.",
        Boolean(token())
      );
    } else if (err.status === 503) {
      setBadge("Not configured", "off");
      showGate(
        "Operator access not configured",
        "The server has not configured platform operator access.",
        Boolean(token())
      );
    } else {
      setBadge("Unavailable", "off");
      showGate("Dashboard unavailable", err.message || "Request failed.", Boolean(token()));
    }
  }

  // --- Boot / loading -------------------------------------------------------

  function renderBotOptions(bots) {
    const select = $("paBot");
    select.replaceChildren();
    if (!bots.length) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "No bots yet";
      select.append(opt);
      select.disabled = true;
      return;
    }
    select.disabled = false;
    for (const summary of bots) {
      const bot = summary.bot || {};
      const opt = document.createElement("option");
      opt.value = bot.id || "";
      const deriv = bot.deriv_account_id
        ? ` · ${bot.deriv_account_id}/${String(bot.deriv_environment || "demo").toUpperCase()}`
        : "";
      const active = state.activeBotId === bot.id ? " · ACTIVE" : "";
      opt.textContent = `${bot.name || "platform-master"} · ${bot.venue || "-"} · ${
        bot.mode || "paper"
      } · ${bot.status || "-"}${deriv}${active}`;
      select.append(opt);
    }
  }

  function renderActiveBotOptions(bots, activeId) {
    const select = $("paActiveBot");
    if (!select) return;
    select.replaceChildren();
    if (!bots.length) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "No bots yet";
      select.append(opt);
      select.disabled = true;
      return;
    }
    select.disabled = false;
    const hasActive = Boolean(activeId && bots.some((s) => s.bot && s.bot.id === activeId));
    if (!hasActive) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "Default fallback (platform-master)";
      select.append(opt);
    }
    for (const summary of bots) {
      const bot = summary.bot || {};
      const opt = document.createElement("option");
      opt.value = bot.id || "";
      const deriv = bot.deriv_account_id
        ? ` · ${bot.deriv_account_id}/${String(bot.deriv_environment || "demo").toUpperCase()}`
        : "";
      opt.textContent = `${bot.name || "platform-master"} · ${bot.venue || "-"} · ${
        bot.mode || "paper"
      } · ${bot.status || "-"}${deriv}`;
      select.append(opt);
    }
    select.value = hasActive ? activeId : "";
  }

  function pickBot(bots) {
    const saved = localStorage.getItem(BOT_KEY) || "";
    let chosen = bots.find((b) => b.bot && b.bot.id === saved);
    if (!chosen && state.activeBotId) {
      chosen = bots.find((b) => b.bot && b.bot.id === state.activeBotId);
    }
    if (!chosen) chosen = bots.find((b) => b.bot && b.bot.name === "platform-master");
    if (!chosen) chosen = bots[0];
    const id = chosen.bot.id;
    localStorage.setItem(BOT_KEY, id);
    $("paBot").value = id;
    return id;
  }

  async function boot() {
    selectTab("overview");
    if (!token()) {
      setBadge("Sign in required", "off");
      showGate("Operator sign-in", DEFAULT_GATE_NOTE, false);
      return;
    }
    setBadge("Checking access...", "");
    try {
      const status = await call("/platform/algo/status");
      const bots = Array.isArray(status.bots) ? status.bots : [];
      state.bots = bots;
      state.activeBotId = status.active_bot_id || null;
      renderBotOptions(bots);
      renderActiveBotOptions(bots, state.activeBotId);
      showContent();
      if (!bots.length) {
        state.data = null;
        renderNoBotMeta(status);
        $("paNoBot").hidden = false;
        $("paDashboard").hidden = true;
        setBadge("No bot yet", "off");
        return;
      }
      $("paNoBot").hidden = true;
      $("paDashboard").hidden = false;
      const id = pickBot(bots);
      await loadPerformance(id);
    } catch (err) {
      handleAccessError(err);
    }
  }

  async function refreshStatusAndSelect(preferredId) {
    const status = await call("/platform/algo/status");
    const bots = Array.isArray(status.bots) ? status.bots : [];
    state.bots = bots;
    state.activeBotId = status.active_bot_id || null;
    renderBotOptions(bots);
    renderActiveBotOptions(bots, state.activeBotId);
    const exists = preferredId && bots.some((s) => s.bot && s.bot.id === preferredId);
    const id = exists ? preferredId : pickBot(bots);
    const select = $("paBot");
    if (select) select.value = id;
    localStorage.setItem(BOT_KEY, id);
    state.deriv.botId = null;
    state.deriv.loaded = false;
    state.deriv.accounts = [];
    state.deriv.configured = false;
    await loadPerformance(id);
  }

  async function loadPerformance(botId) {
    if (state.loading) return;
    state.loading = true;
    $("paRefresh").disabled = true;
    $("paContent").classList.add("pa-loading");
    try {
      const data = await call(`/platform/algo/performance?bot_id=${encodeURIComponent(botId)}`);
      state.data = data;
      if (data.bot && data.bot.id) localStorage.setItem(BOT_KEY, data.bot.id);
      render(data);
      $("paUpdated").textContent = ` Last updated ${fmtTime(data.generated_at_ns)}.`;
    } catch (err) {
      if (err.status === 401 || err.status === 403 || err.status === 503) {
        handleAccessError(err);
        return;
      }
      setBadge("Unavailable", "off");
      $("paUpdated").textContent = ` Could not refresh: ${err.message}`;
    } finally {
      state.loading = false;
      $("paRefresh").disabled = false;
      $("paContent").classList.remove("pa-loading");
    }
  }

  // --- Rendering -----------------------------------------------------------

  function render(data) {
    const bot = data.bot || {};
    if (data.active_bot_id !== undefined) {
      const nextActive = data.active_bot_id || null;
      if (nextActive !== state.activeBotId) {
        state.activeBotId = nextActive;
        try {
          renderActiveBotOptions(state.bots, state.activeBotId);
        } catch (_) {}
      }
    }
    const killed = Boolean(bot.kill_switch) || bot.status === "killed";
    const active = bot.status === "active" && data.scheduler_enabled;
    const label = `${String(bot.status || "unknown").toUpperCase()} · ${String(
      bot.mode || "paper"
    ).toUpperCase()}${data.scheduler_enabled ? " · SCHEDULER ON" : " · SCHEDULER OFF"}`;
    setBadge(label, killed ? "off" : active ? "on" : "");

    renderMeta(data);
    renderDerivAccountSelector(bot);
    loadDerivSymbols().then(() => renderDerivSymbols(bot)).catch(() => {});
    renderDerivSymbols(bot);
    renderAccountSync(data);
    renderKpis(data.kpis || {});
    renderEquity(
      data.equity_curve || [],
      num(
        data.kpis && data.kpis.starting_capital !== undefined && data.kpis.starting_capital !== null
          ? data.kpis.starting_capital
          : data.kpis && data.kpis.capital,
        0
      )
    );
    renderDaily(data.daily_pnl || []);
    renderOpen(data.open_positions || []);
    renderSymbols(data.symbol_performance || []);
    renderExits(data.exit_reasons || []);
    renderClosed(data.closed_positions || []);
    renderDecisions(data.decisions || {});
    renderSlaves(data.slaves || []);
    renderRuns(data.runs || {}, data.latest_run);
    renderOrders(data.orders || {});
  }

  function renderNoBotMeta(status) {
    const wrap = $("paMeta");
    wrap.replaceChildren();
    const add = (label, value, cls) => {
      const chip = make("span", "pa-chip" + (cls ? " " + cls : ""));
      chip.append(make("span", "", label), document.createTextNode(String(value)));
      wrap.append(chip);
    };
    add("Scheduler", status.scheduler_enabled ? "on" : "off", status.scheduler_enabled ? "good" : "");
    add("Run", status.run_active ? "in progress" : "idle");
    add("Bot", "none persisted yet");
  }

  function renderMeta(data) {
    const wrap = $("paMeta");
    wrap.replaceChildren();
    const bot = data.bot || {};
    const add = (label, value, cls) => {
      const chip = make("span", "pa-chip" + (cls ? " " + cls : ""));
      chip.append(make("span", "", label), document.createTextNode(String(value)));
      wrap.append(chip);
    };
    add(
      "Status",
      bot.status || "unknown",
      bot.status === "active" ? "good" : bot.status === "killed" ? "bad" : ""
    );
    add(
      "Mode",
      bot.mode === "live" ? `live${data.live_dry_run ? " (dry-run)" : ""}` : bot.mode || "paper"
    );
    add("Venue", bot.venue || "-");
    const isActive = Boolean(data.active_bot_id && bot.id === data.active_bot_id);
    add(
      "Auto-trade",
      isActive ? (bot.status === "active" && !bot.kill_switch ? "ACTIVE" : "selected (inactive)") : "no",
      isActive ? (bot.status === "active" && !bot.kill_switch ? "good" : "bad") : ""
    );
    add("Scheduler", data.scheduler_enabled ? "on" : "off", data.scheduler_enabled ? "good" : "");
    add("Run", data.run_active ? "in progress" : "idle");
    add(
      "Kill switch",
      bot.kill_switch ? "ENGAGED" : "clear",
      bot.kill_switch ? "bad" : "good"
    );
    add("Cadence", `${num(bot.cadence_sec, 0)}s`);
    const universe = Array.isArray(bot.symbol_universe) ? bot.symbol_universe : [];
    add("Universe", universe.length ? universe.join(", ") : "-");
    const ladder = Array.isArray(bot.ladder) ? bot.ladder : [];
    add("Ladder", ladder.length ? ladder.join(" / ") : "-");
    add("Capital", plainMoney(bot.capital));
    const derivLabel = bot.deriv_account_id
      ? `${bot.deriv_account_id} · ${String(bot.deriv_environment || "demo").toUpperCase()}`
      : "auto (demo)";
    add("Deriv account", derivLabel, bot.deriv_account_id ? "good" : "");
    const latest = data.latest_run;
    add(
      "Latest run",
      latest ? `${latest.status} · ${fmtTime(latest.started_at)}` : "never",
      latest && latest.status === "error" ? "bad" : ""
    );
  }

  function renderAccountSync(data) {
    const box = $("paDerivSync");
    if (!box) return;
    box.replaceChildren();
    const bot = data.bot || {};
    const sync = data.account_sync;
    if (sync) {
      const line = make("span", "pa-syncLine " + (sync.ok ? "pa-syncOk" : "pa-syncErr"));
      if (sync.ok) {
        const ageSec = Math.max(0, Math.round(num(sync.age_ns, 0) / 1e9));
        const cur = sync.currency ? ` ${sync.currency}` : "";
        const warnings =
          Array.isArray(sync.warnings) && sync.warnings.length
            ? ` · warnings: ${sync.warnings.join("; ")}`
            : "";
        line.textContent =
          `Account sync OK · ${sync.account_id || "-"} · ${String(sync.environment || "").toUpperCase()}${cur}` +
          ` · balance ${money(sync.balance)} · equity ${money(sync.equity)}` +
          ` · open PnL ${money(sync.open_pnl, true)} · realized ${money(sync.realized_pnl, true)}` +
          ` · ${num(sync.open_contracts, 0)} open / ${num(sync.closed_contracts, 0)} closed contracts` +
          ` · fetched ${ageSec}s ago${sync.cached ? " (cached 15s)" : ""}${warnings}`;
      } else {
        line.textContent =
          `Account sync FAILED · ${sync.error || "unknown error"}` +
          (sync.selected_account_id
            ? ` · selected ${sync.selected_account_id} (${String(sync.selected_environment || "").toUpperCase()})`
            : "");
      }
      box.append(line);
      return;
    }
    if (String(bot.venue || "").toLowerCase() === "deriv") {
      box.append(make("span", "pa-sub", "Deriv venue sync metadata is not available in this response."));
    } else {
      box.append(
        make(
          "span",
          "pa-sub",
          "Showing platform ledger metrics for this bot. Save a Deriv account above to bind and watch the Deriv execution bot synced to that account."
        )
      );
    }
  }

  // --- Deriv execution account selector ------------------------------------

  function currentBot() {
    return (state.data && state.data.bot) || null;
  }

  function derivSelectedAccount() {
    const sel = $("paDerivAccountSelect");
    const id = sel ? sel.value : "";
    if (!id) return null;
    return state.deriv.accounts.find((a) => a.account_id === id) || null;
  }

  function updateDerivConfirmVisibility() {
    const acct = derivSelectedAccount();
    const wrap = $("paDerivConfirmWrap");
    const checkbox = $("paDerivConfirmReal");
    const isReal = Boolean(acct && acct.environment === "real");
    wrap.hidden = !isReal;
    if (!isReal && checkbox) checkbox.checked = false;
    const save = $("paDerivAccountSave");
    if (save) save.disabled = !state.deriv.loaded || !state.deriv.configured;
  }

  function populateDerivSelect(bot) {
    const select = $("paDerivAccountSelect");
    const msg = $("paDerivAccountMsg");
    const save = $("paDerivAccountSave");
    select.replaceChildren();
    if (!state.deriv.configured) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "Server PAT not configured";
      select.append(opt);
      select.disabled = true;
      if (save) save.disabled = true;
      msg.textContent = state.deriv.message || "Set PLATFORM_ALGO_DERIV_PAT on the server to list Deriv accounts.";
      select.dataset.initialised = "1";
      updateDerivCurrent(bot);
      return;
    }
    if (!state.deriv.accounts.length) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "No Deriv accounts visible to PAT";
      select.append(opt);
      select.disabled = true;
      if (save) save.disabled = true;
      msg.textContent = "The configured PAT returned no options trading accounts.";
      select.dataset.initialised = "1";
      updateDerivCurrent(bot);
      return;
    }
    const autoOpt = document.createElement("option");
    autoOpt.value = "";
    autoOpt.textContent = "Auto — default DEMO account";
    select.append(autoOpt);
    for (const a of state.deriv.accounts) {
      const opt = document.createElement("option");
      const envLabel = String(a.environment || "").toUpperCase();
      const bal = a.balance === null || a.balance === undefined ? "" : ` · bal ${num(a.balance, 0)}`;
      const cur = a.currency ? ` ${a.currency}` : "";
      opt.value = a.account_id;
      opt.textContent = `${a.account_id} · ${envLabel}${cur}${bal}`;
      select.append(opt);
    }
    select.disabled = false;
    select.value = bot && bot.deriv_account_id ? bot.deriv_account_id : "";
    if (select.value !== (bot && bot.deriv_account_id ? bot.deriv_account_id : "")) {
      // Selected account disappeared from the PAT list; fall back to auto.
      select.value = "";
    }
    if (save) save.disabled = false;
    msg.textContent = "";
    select.dataset.initialised = "1";
    updateDerivConfirmVisibility();
    updateDerivCurrent(bot);
  }

  function updateDerivCurrent(bot) {
    const el = $("paDerivCurrent");
    if (!el) return;
    if (!bot) {
      el.textContent = "";
      return;
    }
    if (bot.deriv_account_id) {
      el.textContent = `Current: ${bot.deriv_account_id} · ${String(
        bot.deriv_environment || "demo"
      ).toUpperCase()}`;
    } else {
      el.textContent = "Current: auto (demo)";
    }
  }

  async function loadDerivAccounts(bot, force) {
    if (!bot || !bot.id) return;
    if (!force && state.deriv.loaded && state.deriv.botId === bot.id) return;
    if (state.deriv.loading && state.deriv.botId === bot.id) return;
    state.deriv.botId = bot.id;
    state.deriv.loading = true;
    state.deriv.loaded = false;
    const select = $("paDerivAccountSelect");
    const msg = $("paDerivAccountMsg");
    const save = $("paDerivAccountSave");
    if (select) {
      select.disabled = true;
      select.replaceChildren();
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "Loading Deriv accounts…";
      select.append(opt);
    }
    if (save) save.disabled = true;
    if (msg) msg.textContent = "";
    try {
      const res = await call(
        `/platform/algo/deriv/accounts?bot_id=${encodeURIComponent(bot.id)}`
      );
      if (state.deriv.botId !== bot.id) return;
      state.deriv.configured = res.configured !== false;
      state.deriv.message = res.message || "";
      state.deriv.accounts = Array.isArray(res.accounts) ? res.accounts : [];
      state.deriv.loaded = true;
      populateDerivSelect((state.data && state.data.bot) || bot);
    } catch (err) {
      if (state.deriv.botId !== bot.id) return;
      state.deriv.configured = false;
      state.deriv.accounts = [];
      state.deriv.message = err.message || "Could not load Deriv accounts";
      state.deriv.loaded = true;
      populateDerivSelect((state.data && state.data.bot) || bot);
    } finally {
      if (state.deriv.botId === bot.id) state.deriv.loading = false;
    }
  }

  function renderDerivAccountSelector(bot) {
    updateDerivCurrent(bot);
    if (!bot || !bot.id) return;
    const force = state.deriv.botId !== bot.id;
    if (force) {
      state.deriv.loaded = false;
      state.deriv.accounts = [];
      state.deriv.configured = false;
    }
    if (!force && state.deriv.loaded) {
      // Keep the operator's current dropdown choice; only set it on first load.
      if (!$("paDerivAccountSelect").dataset.initialised) {
        $("paDerivAccountSelect").dataset.initialised = "1";
        populateDerivSelect(bot);
      }
      return;
    }
    const select = $("paDerivAccountSelect");
    if (select) delete select.dataset.initialised;
    loadDerivAccounts(bot, true);
  }

  async function loadDerivSymbols() {
    if (state.deriv.symbolsLoaded) return;
    try {
      const res = await call("/platform/algo/deriv/symbols");
      state.deriv.symbols = Array.isArray(res.symbols) ? res.symbols : [];
      state.deriv.symbolsLoaded = true;
    } catch (_) {
      state.deriv.symbols = [];
      state.deriv.symbolsLoaded = true;
    }
  }

  function renderDerivSymbols(bot) {
    const box = $("paDerivSymbols");
    if (!box) return;
    box.replaceChildren();
    const selected = new Set(Array.isArray(bot && bot.symbol_universe) ? bot.symbol_universe : []);
    const symbols = state.deriv.symbols.length ? state.deriv.symbols : [];
    if (!symbols.length) {
      box.append(make("span", "pa-sub", "No Deriv symbol list loaded."));
      return;
    }
    for (const s of symbols) {
      const label = make("label", "pa-sub");
      label.style.display = "inline-flex";
      label.style.alignItems = "center";
      label.style.gap = "6px";
      label.style.padding = "4px 8px";
      label.style.border = "1px solid #2a2f3a";
      label.style.borderRadius = "6px";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.value = s.symbol;
      cb.checked = selected.has(s.symbol);
      cb.dataset.derivSymbol = "1";
      label.append(cb, document.createTextNode(String(s.symbol)));
      box.append(label);
    }
  }

  function selectedDerivSymbols() {
    return Array.from(document.querySelectorAll('input[data-deriv-symbol="1"]:checked')).map((el) => el.value);
  }

  async function saveDerivSymbols() {
    const bot = currentBot();
    const msg = $("paDerivSymbolsMsg");
    if (!bot || !bot.id) return;
    const symbols = selectedDerivSymbols();
    if (!symbols.length) {
      if (msg) msg.textContent = "Select at least one symbol.";
      return;
    }
    if (msg) msg.textContent = "Saving symbols...";
    try {
      const res = await call("/platform/algo/config", {
        method: "PUT",
        body: JSON.stringify({ bot_id: bot.id, venue: bot.venue, symbols }),
      });
      if (msg) msg.textContent = `Saved ${symbols.length} symbol(s).`;
      await refreshStatusAndSelect((res && res.bot && res.bot.id) || bot.id);
    } catch (err) {
      if (msg) msg.textContent = err.message || "Could not save symbols";
    }
  }

  async function runEdgeResearch() {
    const bot = currentBot();
    const out = $("paEdgeResearchOut");
    const msg = $("paDerivSymbolsMsg");
    if (!bot || !bot.id) return;
    const symbols = selectedDerivSymbols();
    if (out) out.textContent = "Running AI edge research (local stats + web snippets + LLM)...";
    if (msg) msg.textContent = "Research running...";
    try {
      const res = await call("/platform/algo/edge-research", {
        method: "POST",
        body: JSON.stringify({ bot_id: bot.id, venue: bot.venue, symbols: symbols.length ? symbols : undefined, auto_apply_symbols: false, question: "Find edge strategy and best symbols for this Deriv bot. Suggest search/backtest plan." }),
      });
      if (out) out.textContent = JSON.stringify(res, null, 2);
      if (msg) msg.textContent = res.llm_error ? `Research finished (LLM warning: ${res.llm_error})` : "Research finished.";
    } catch (err) {
      if (out) out.textContent = "";
      if (msg) msg.textContent = err.message || "Edge research failed";
    }
  }

  function initDerivAccountEvents() {
    const select = $("paDerivAccountSelect");
    const save = $("paDerivAccountSave");
    const msg = $("paDerivAccountMsg");
    const saveSymbols = $("paDerivSymbolsSave");
    const researchBtn = $("paEdgeResearchBtn");
    if (saveSymbols) saveSymbols.addEventListener("click", () => { void saveDerivSymbols(); });
    if (researchBtn) researchBtn.addEventListener("click", () => { void runEdgeResearch(); });
    if (!select || !save) return;
    select.addEventListener("change", () => {
      updateDerivConfirmVisibility();
      if (msg) msg.textContent = "";
    });
    save.addEventListener("click", async () => {
      const bot = currentBot();
      if (!bot) return;
      const acct = derivSelectedAccount();
      const accountId = select.value || "";
      const env = acct ? acct.environment : "";
      const checkbox = $("paDerivConfirmReal");
      if (env === "real" && !(checkbox && checkbox.checked)) {
        if (msg) msg.textContent = "Tick the REAL confirmation box to save a real account.";
        return;
      }
      save.disabled = true;
      if (msg) msg.textContent = "Saving…";
      try {
        const payload = {
          bot_id: bot.id,
          venue: bot.venue,
          deriv_account_id: accountId,
          deriv_environment: accountId ? env : "",
        };
        if (env === "real") payload.confirm_real = true;
        const res = await call("/platform/algo/config", {
          method: "PUT",
          body: JSON.stringify(payload),
        });
        if (checkbox) checkbox.checked = false;
        const updated = (res && res.bot) || null;
        const targetId = updated && updated.id ? updated.id : bot.id;
        const boundNote =
          updated && updated.venue === "deriv"
            ? ` Bound to ${updated.venue} bot${updated.deriv_account_id ? ` (${updated.deriv_account_id} · ${String(updated.deriv_environment || "demo").toUpperCase()})` : ""}, now active for auto-trade.`
            : "";
        if (msg) {
          msg.textContent = accountId
            ? `Saved. Platform bot will trade with ${accountId} (${String(env).toUpperCase()}).${boundNote}`
            : `Saved. Platform bot will auto-select the default demo account.${boundNote}`;
        }
        state.deriv.botId = null;
        state.deriv.loaded = false;
        state.deriv.accounts = [];
        state.deriv.configured = false;
        select.dataset.initialised = "";
        await refreshStatusAndSelect(targetId);
      } catch (err) {
        if (msg) msg.textContent = err.message || "Save failed";
      } finally {
        save.disabled = false;
        updateDerivConfirmVisibility();
      }
    });
  }

  function renderKpis(k) {
    const wrap = $("paKpis");
    wrap.replaceChildren();
    const add = (label, value, sub, cls) => {
      const card = make("div", "pa-kpi");
      card.append(make("div", "pa-kpi__label", label));
      card.append(make("div", "pa-kpi__value" + (cls ? " " + cls : ""), value));
      card.append(make("div", "pa-kpi__sub", sub));
      wrap.append(card);
    };
    const venueEquity =
      k.equity !== undefined && k.equity !== null
        ? num(k.equity, 0)
        : k.account_equity !== undefined && k.account_equity !== null
          ? num(k.account_equity, 0)
          : null;
    const equity = venueEquity !== null ? venueEquity : num(k.capital, 0) + num(k.realized_pnl, 0);
    const equitySub =
      venueEquity !== null
        ? `Balance ${plainMoney(k.account_balance !== undefined ? k.account_balance : k.capital)} · Open PnL ${money(
            k.open_pnl,
            true
          )} · Fees ${plainMoney(k.fees_paid)}`
        : `Capital ${plainMoney(k.capital)} · Fees ${plainMoney(k.fees_paid)}`;
    add(
      "Equity",
      plainMoney(equity),
      equitySub,
      pnlClass(venueEquity !== null && k.open_pnl !== undefined ? k.open_pnl : k.realized_pnl)
    );
    add(
      "Realized PnL",
      money(k.realized_pnl, true),
      `Today ${money(k.realized_pnl_today, true)} · 7d ${money(k.realized_pnl_7d, true)} · 30d ${money(
        k.realized_pnl_30d,
        true
      )}`,
      pnlClass(k.realized_pnl)
    );
    add(
      "Return",
      pct(k.return_pct, true),
      "Realized PnL on capital since inception",
      pnlClass(k.return_pct)
    );
    add(
      "Win rate",
      `${num(k.win_rate_pct, 0).toFixed(1)}%`,
      `${num(k.winning_trades, 0)}W / ${num(k.losing_trades, 0)}L of ${num(k.closed_trades, 0)} closed`,
      ""
    );
    const pf =
      k.profit_factor === null || k.profit_factor === undefined
        ? num(k.gross_profit, 0) > 0
          ? "∞"
          : "-"
        : num(k.profit_factor, 0).toFixed(2);
    add(
      "Profit factor",
      pf,
      `Gross +${plainMoney(k.gross_profit)} / -${plainMoney(k.gross_loss)}`,
      ""
    );
    add(
      "Max drawdown",
      money(-num(k.max_drawdown, 0), false),
      `${num(k.max_drawdown_pct, 0).toFixed(2)}% from peak equity`,
      num(k.max_drawdown, 0) > 0 ? "down" : ""
    );
    const streak = num(k.current_streak, 0);
    const streakText = streak > 0 ? `${streak}W` : streak < 0 ? `${-streak}L` : "-";
    add(
      "Trades",
      String(num(k.closed_trades, 0)),
      `Expectancy ${money(k.expectancy, true)} · Streak ${streakText} · Max ${num(
        k.max_win_streak,
        0
      )}W/${num(k.max_loss_streak, 0)}L`,
      ""
    );
    add(
      "Open positions",
      String(num(k.open_positions, 0)),
      `Exposure ${plainMoney(k.open_exposure)} · Best ${money(k.best_trade, true)} · Worst ${money(
        k.worst_trade,
        true
      )}`,
      ""
    );
  }

  function renderEquity(curve, capital) {
    const box = $("paEquity");
    box.replaceChildren();
    if (!curve.length) {
      box.append(empty("No closed trades yet. The equity curve appears after the first closed position."));
      return;
    }
    const W = 860;
    const H = 260;
    const padL = 68;
    const padR = 16;
    const padT = 14;
    const padB = 26;
    let min = capital;
    let max = capital;
    for (const point of curve) {
      const v = num(point.equity, capital);
      if (v < min) min = v;
      if (v > max) max = v;
    }
    if (max === min) {
      max += 1;
      min -= 1;
    }
    const padding = (max - min) * 0.08;
    min -= padding;
    max += padding;
    const x = (i) =>
      padL + (curve.length === 1 ? (W - padL - padR) / 2 : (i * (W - padL - padR)) / (curve.length - 1));
    const y = (v) => padT + ((max - v) * (H - padT - padB)) / (max - min);

    const svg = svgEl("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": "Equity curve" });

    for (let g = 0; g <= 4; g++) {
      const value = min + ((max - min) * g) / 4;
      const yy = y(value);
      svg.append(svgEl("line", { x1: padL, x2: W - padR, y1: yy, y2: yy, class: "pa-eq-grid" }));
      const label = svgEl("text", {
        x: padL - 8,
        y: yy + 3,
        "text-anchor": "end",
        class: "pa-eq-axis",
      });
      label.textContent = compactMoney(value);
      svg.append(label);
    }

    if (capital >= min && capital <= max) {
      const cy = y(capital);
      svg.append(
        svgEl("line", { x1: padL, x2: W - padR, y1: cy, y2: cy, class: "pa-eq-baseline" })
      );
      const capLabel = svgEl("text", {
        x: W - padR,
        y: cy - 5,
        "text-anchor": "end",
        class: "pa-eq-axis",
      });
      capLabel.textContent = `capital ${compactMoney(capital)}`;
      svg.append(capLabel);
    }

    const points = curve.map((point, i) => [x(i), y(num(point.equity, capital))]);
    let d = "";
    for (let i = 0; i < points.length; i++) {
      d += `${i === 0 ? "M" : "L"}${points[i][0].toFixed(1)} ${points[i][1].toFixed(1)} `;
    }
    if (points.length > 1) {
      const area =
        `${d}L${points[points.length - 1][0].toFixed(1)} ${(H - padB).toFixed(1)} ` +
        `L${points[0][0].toFixed(1)} ${(H - padB).toFixed(1)} Z`;
      svg.append(svgEl("path", { d: area, class: "pa-eq-area" }));
    }
    svg.append(svgEl("path", { d, class: "pa-eq-line" }));
    const last = points[points.length - 1];
    svg.append(svgEl("circle", { cx: last[0], cy: last[1], r: 3.5, class: "pa-eq-dot" }));

    const first = curve[0];
    const tail = curve[curve.length - 1];
    const firstLabel = svgEl("text", {
      x: padL,
      y: H - 8,
      "text-anchor": "start",
      class: "pa-eq-axis",
    });
    firstLabel.textContent = fmtShortTime(first.closed_at);
    svg.append(firstLabel);
    if (curve.length > 1) {
      const lastLabel = svgEl("text", {
        x: W - padR,
        y: H - 8,
        "text-anchor": "end",
        class: "pa-eq-axis",
      });
      lastLabel.textContent = fmtShortTime(tail.closed_at);
      svg.append(lastLabel);
    }
    box.append(svg);
  }

  function renderDaily(daily) {
    const box = $("paDaily");
    box.replaceChildren();
    if (!daily.length) {
      box.append(empty("No closed trades yet."));
      return;
    }
    const rows = daily.slice(-30);
    const maxAbs = rows.reduce((m, r) => Math.max(m, Math.abs(num(r.pnl, 0))), 0) || 1;
    const total = rows.reduce((sum, r) => sum + num(r.pnl, 0), 0);

    const summary = make("div", "pa-barSummary");
    summary.append(
      make("span", "", `Last ${rows.length} day${rows.length === 1 ? "" : "s"}: ${money(total, true)}`),
      make("span", "", `${rows[0].day} -> ${rows[rows.length - 1].day}`)
    );
    box.append(summary);

    const wrap = make("div", "pa-bars");
    const labelEvery = Math.max(1, Math.ceil(rows.length / 6));
    rows.forEach((r, i) => {
      const pnl = num(r.pnl, 0);
      const col = make("div", "pa-barCol");
      const track = make("div", "pa-barTrack");
      track.title = `${r.day}: ${money(pnl, true)} · ${r.trades} trades · ${r.wins}W`;
      const bar = make("div", "pa-bar " + (pnl >= 0 ? "pos" : "neg"));
      bar.style.height = `${Math.max(2, (Math.abs(pnl) / maxAbs) * 48).toFixed(1)}%`;
      track.append(bar);
      const showLabel = i === 0 || i === rows.length - 1 || i % labelEvery === 0;
      const label = make("div", "pa-barLabel", showLabel ? String(r.day || "").slice(5) : "");
      col.append(track, label);
      wrap.append(col);
    });
    box.append(wrap);
  }

  async function closeDerivPosition(row) {
    const bot = currentBot();
    if (!bot || !bot.id) return;
    const meta = row.metadata || {};
    const contractId = row.contract_id || meta.contract_id || row.id;
    if (!contractId) return;
    const ok = window.confirm(`Close Deriv contract ${contractId} for ${row.symbol || "position"}?`);
    if (!ok) return;
    try {
      await call("/platform/algo/deriv/close", {
        method: "POST",
        body: JSON.stringify({ bot_id: bot.id, venue: bot.venue, contract_id: Number(contractId), stake: Number(row.quantity || 0) }),
      });
      await refreshStatusAndSelect(bot.id);
    } catch (err) {
      window.alert(err.message || "Failed to close contract");
    }
  }

  function renderOpen(rows) {
    renderTable(
      $("paOpen"),
      [
        "Symbol",
        "Side",
        { label: "Qty / stake", cls: "num" },
        { label: "Entry", cls: "num" },
        { label: "Mark", cls: "num" },
        { label: "PnL", cls: "num" },
        { label: "Stop", cls: "num" },
        { label: "Target", cls: "num" },
        "Opened",
        "Action",
      ],
      rows,
      "No open positions.",
      (row, tr) => {
        const meta = row.metadata || {};
        tr.append(cell(row.symbol, "mono"));
        const side = cell("");
        side.append(pill(row.side || "-", row.side === "long" ? "long" : "short"));
        tr.append(side);
        tr.append(cell(qty(row.quantity), "num"));
        tr.append(cell(price(row.entry_price), "num"));
        const mark = meta.current_spot !== undefined ? meta.current_spot : row.entry_price;
        tr.append(cell(price(mark), "num"));
        const pnl =
          row.unrealized_pnl !== undefined && row.unrealized_pnl !== null
            ? row.unrealized_pnl
            : row.profit !== undefined && row.profit !== null
              ? row.profit
              : meta.profit;
        tr.append(cell(money(pnl, true), "num " + pnlClass(pnl)));
        tr.append(cell(price(row.stop_loss), "num"));
        tr.append(cell(price(row.take_profit), "num"));
        tr.append(cell(fmtTime(row.opened_at), "mono dim"));
        const action = cell("");
        const bot = currentBot();
        const contractId = row.contract_id || meta.contract_id || (String(row.id || "").match(/^\d+$/) ? row.id : null);
        if (bot && String(bot.venue || "").toLowerCase() === "deriv" && contractId) {
          const btn = make("button", "pa-ghost", "Close");
          btn.type = "button";
          btn.style.padding = "4px 8px";
          btn.addEventListener("click", () => { void closeDerivPosition(row); });
          action.append(btn);
        } else {
          action.append(make("span", "pa-sub", "-"));
        }
        tr.append(action);
      }
    );
  }

  function renderSymbols(rows) {
    renderTable(
      $("paSymbols"),
      ["Symbol", { label: "Trades", cls: "num" }, { label: "Win rate", cls: "num" }, { label: "PnL", cls: "num" }, { label: "Gross + / -", cls: "num" }],
      rows,
      "No closed trades yet.",
      (row, tr) => {
        tr.append(cell(row.symbol, "mono"));
        tr.append(cell(String(num(row.trades, 0)), "num"));
        tr.append(cell(`${num(row.win_rate_pct, 0).toFixed(1)}%`, "num"));
        tr.append(cell(money(row.pnl, true), "num " + pnlClass(row.pnl)));
        tr.append(
          cell(`+${plainMoney(row.gross_profit)} / -${plainMoney(row.gross_loss)}`, "num dim")
        );
      }
    );
  }

  function renderExits(rows) {
    renderTable(
      $("paExits"),
      ["Exit reason", { label: "Trades", cls: "num" }, { label: "PnL", cls: "num" }],
      rows,
      "No closed trades yet.",
      (row, tr) => {
        tr.append(cell(row.reason || "unknown", "mono"));
        tr.append(cell(String(num(row.count, 0)), "num"));
        tr.append(cell(money(row.pnl, true), "num " + pnlClass(row.pnl)));
      }
    );
  }

  function renderClosed(rows) {
    renderTable(
      $("paClosed"),
      ["Closed", "Symbol", "Side", { label: "Entry", cls: "num" }, { label: "Exit", cls: "num" }, { label: "PnL", cls: "num" }, "Reason"],
      rows,
      "No closed trades yet.",
      (row, tr) => {
        tr.append(cell(fmtTime(row.closed_at), "mono dim"));
        tr.append(cell(row.symbol, "mono"));
        const side = cell("");
        side.append(pill(row.side || "-", row.side === "long" ? "long" : "short"));
        tr.append(side);
        tr.append(cell(price(row.entry_price), "num"));
        tr.append(cell(price(row.exit_price), "num"));
        tr.append(cell(money(row.realized_pnl, true), "num " + pnlClass(row.realized_pnl)));
        tr.append(cell(row.exit_reason || "unknown", "mono dim"));
        makeRowClickable(tr, `Closed trade \u00b7 ${row.symbol || "-"}`, () =>
          detailList([
            ["Closed", fmtTime(row.closed_at)],
            ["Symbol", row.symbol || "-"],
            ["Side", row.side || "-"],
            ["Entry", price(row.entry_price)],
            ["Exit", price(row.exit_price)],
            ["PnL", money(row.realized_pnl, true)],
            ["Reason", row.exit_reason || "unknown"],
          ])
        );
      },
      100
    );
  }

  function renderDecisions(data) {
    const mixBox = $("paDecisionMix");
    mixBox.replaceChildren();
    const breakdown = data.decision_breakdown || {};
    const order = ["BUY", "SELL", "WAIT", "NO_TRADE"];
    const keys = order.filter((key) => breakdown[key] !== undefined);
    for (const key of Object.keys(breakdown)) {
      if (!keys.includes(key)) keys.push(key);
    }
    if (!keys.length) {
      mixBox.append(make("span", "pa-empty", "No decisions recorded yet."));
    } else {
      for (const key of keys) {
        const item = make("span", "pa-mixPill");
        item.append(pill(key, ""), make("strong", "", String(num(breakdown[key], 0))));
        mixBox.append(item);
      }
      mixBox.append(make("span", "pa-mixPill", `Sampled: ${num(data.sampled, 0)}`));
    }

    const reasonsBox = $("paReasons");
    reasonsBox.replaceChildren();
    const reasons = Object.entries(data.reason_breakdown || {}).sort(
      (a, b) => num(b[1], 0) - num(a[1], 0)
    );
    if (!reasons.length) {
      reasonsBox.append(empty("No decision reasons recorded yet."));
    } else {
      const list = make("div", "pa-barsList");
      const max = num(reasons[0][1], 1) || 1;
      for (const [key, count] of reasons) {
        const row = make("div", "pa-barRow");
        row.append(make("div", "pa-barRow__label", key));
        const track = make("div", "pa-barRow__track");
        const fill = make("div", "pa-barRow__fill");
        fill.style.width = `${Math.max(3, (num(count, 0) / max) * 100).toFixed(1)}%`;
        track.append(fill);
        row.append(track, make("div", "pa-barRow__count", String(num(count, 0))));
        list.append(row);
      }
      reasonsBox.append(list);
    }

    renderTable(
      $("paDecisions"),
      ["Time", "Symbol", "Decision", { label: "Score", cls: "num" }, { label: "Conf", cls: "num" }, "Used sources", "Explanation"],
      data.recent || [],
      "No decisions recorded yet.",
      (row, tr) => {
        tr.append(cell(fmtTime(row.created_at), "mono dim"));
        tr.append(cell(row.symbol, "mono"));
        const decision = cell("");
        decision.append(pill(row.decision || "-", ""));
        tr.append(decision);
        tr.append(cell(num(row.score, 0).toFixed(3), "num"));
        tr.append(cell(num(row.confidence, 0).toFixed(2), "num"));
        const sources = Array.isArray(row.used_sources) ? row.used_sources.join(", ") : "";
        const sourcesCell = cell(sources || "-", "grow mono dim");
        sourcesCell.title = sources;
        tr.append(sourcesCell);
        let snippet = "";
        const exp = row.explanation;
        if (exp && Array.isArray(exp.ensemble)) snippet = exp.ensemble.join(" · ");
        else if (typeof exp === "string") snippet = exp;
        else if (exp !== null && exp !== undefined) snippet = JSON.stringify(exp);
        const expCell = cell(
          snippet.length > 130 ? `${snippet.slice(0, 127)}...` : snippet || "-",
          "grow dim"
        );
        expCell.title = snippet;
        tr.append(expCell);
        makeRowClickable(tr, `Decision \u00b7 ${row.symbol || "-"}`, () =>
          detailList([
            ["Time", fmtTime(row.created_at)],
            ["Symbol", row.symbol || "-"],
            ["Decision", row.decision || "-"],
            ["Score", num(row.score, 0).toFixed(3)],
            ["Confidence", num(row.confidence, 0).toFixed(2)],
            ["Used sources", sources || "-"],
            ["Explanation", snippet || "-"],
            ["Raw", safeJson(exp)],
          ])
        );
      },
      100
    );
  }

  function safeJson(value) {
    if (value === null || value === undefined) return "-";
    if (typeof value === "string") return value;
    try {
      return JSON.stringify(value, null, 2);
    } catch (_) {
      return String(value);
    }
  }

  function detailList(rows) {
    const dl = make("dl", "pa-detail");
    for (const [label, value] of rows) {
      const line = document.createElement("div");
      line.append(make("dt", "", label), make("dd", "", value));
      dl.append(line);
    }
    return dl;
  }

  function makeRowClickable(tr, title, buildContent) {
    tr.classList.add("pa-rowClick");
    tr.tabIndex = 0;
    const open = () => openDrawer(title, buildContent());
    tr.addEventListener("click", open);
    tr.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        open();
      }
    });
  }

  // --- Tabs / drawer -------------------------------------------------------

  const drawer = $("paDrawer");

  function selectTab(name) {
    for (const btn of document.querySelectorAll("#paTabs .pa-tab")) {
      btn.setAttribute("aria-selected", btn.dataset.tab === name ? "true" : "false");
    }
    for (const panel of document.querySelectorAll(".pa-tabPanel")) {
      panel.hidden = panel.dataset.tabPanel !== name;
    }
  }

  function openDrawer(title, content) {
    const stash = $("paMetaStash");
    const meta = $("paMeta");
    if (stash && meta && meta.parentNode !== stash) stash.append(meta);
    $("paDrawerTitle").textContent = title;
    const body = $("paDrawerBody");
    body.replaceChildren();
    if (content) body.append(content);
    drawer.hidden = false;
    drawer.setAttribute("aria-hidden", "false");
    $("paDrawerClose").focus();
  }

  function closeDrawer() {
    if (!drawer || drawer.hidden) return;
    drawer.hidden = true;
    drawer.setAttribute("aria-hidden", "true");
  }

  $("paTabs").addEventListener("click", (event) => {
    const btn = event.target.closest(".pa-tab");
    if (btn && btn.dataset.tab) selectTab(btn.dataset.tab);
  });

  drawer.addEventListener("click", (event) => {
    if (event.target.closest("[data-drawer-close]")) closeDrawer();
  });

  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeDrawer();
  });

  $("paDetailsBtn").addEventListener("click", () => {
    openDrawer("Bot details", $("paMeta"));
  });

  function renderSlaves(rows) {
    renderTable(
      $("paSlaves"),
      ["Slave", { label: "Reports", cls: "num" }, { label: "Voting", cls: "num" }, { label: "Vetoes", cls: "num" }, { label: "Unavailable", cls: "num" }, { label: "Avg conf", cls: "num" }, "Last seen"],
      rows,
      "No persisted slave reports yet.",
      (row, tr) => {
        tr.append(cell(row.slave_id, "mono"));
        const reports = num(row.reports, 0) || 1;
        tr.append(cell(String(num(row.reports, 0)), "num"));
        tr.append(cell(`${((num(row.vote_eligible_reports, 0) / reports) * 100).toFixed(0)}%`, "num"));
        tr.append(cell(String(num(row.vetoes, 0)), "num"));
        tr.append(cell(`${((num(row.unavailable_reports, 0) / reports) * 100).toFixed(0)}%`, "num"));
        tr.append(cell(num(row.avg_confidence, 0).toFixed(2), "num"));
        tr.append(cell(fmtTime(row.last_seen_ns), "mono dim"));
      }
    );
  }

  function renderRuns(runs, latest) {
    const statsBox = $("paRunStats");
    statsBox.replaceChildren();
    const add = (label, value) => {
      const chip = make("span", "pa-miniStat");
      chip.append(document.createTextNode(label), make("strong", "", String(value)));
      statsBox.append(chip);
    };
    add("Sampled", num(runs.sampled, 0));
    add("OK", num(runs.ok, 0));
    add("Errors", num(runs.error, 0));
    add("Running", num(runs.running, 0));
    add(
      "Avg duration",
      runs.avg_duration_ms === null || runs.avg_duration_ms === undefined
        ? "-"
        : `${num(runs.avg_duration_ms, 0).toFixed(0)} ms`
    );
    if (latest) {
      add("Latest", `${latest.status} · ${fmtTime(latest.started_at)}`);
    }

    renderTable(
      $("paRuns"),
      ["Started", "Status", { label: "Symbols", cls: "num" }, { label: "Decisions", cls: "num" }, { label: "Duration", cls: "num" }, "Error"],
      runs.recent || [],
      "No runs recorded yet.",
      (row, tr) => {
        tr.append(cell(fmtTime(row.started_at), "mono dim"));
        const status = cell("");
        status.append(pill(row.status || "-", ""));
        tr.append(status);
        tr.append(cell(String(num(row.symbols_scanned, 0)), "num"));
        tr.append(cell(String(num(row.decisions_count, 0)), "num"));
        const duration =
          row.finished_at && num(row.finished_at, 0) >= num(row.started_at, 0)
            ? `${((num(row.finished_at, 0) - num(row.started_at, 0)) / 1e6).toFixed(0)} ms`
            : "running";
        tr.append(cell(duration, "num"));
        const err = cell(row.error || "", "grow dim");
        if (row.error) {
          err.title = row.error;
          err.textContent = row.error.length > 120 ? `${row.error.slice(0, 117)}...` : row.error;
        } else {
          err.textContent = "-";
        }
        tr.append(err);
      },
      30
    );
  }

  function renderOrders(orders) {
    const statsBox = $("paOrderStats");
    statsBox.replaceChildren();
    const add = (label, value) => {
      const chip = make("span", "pa-miniStat");
      chip.append(document.createTextNode(label), make("strong", "", String(value)));
      statsBox.append(chip);
    };
    add("Sampled", num(orders.sampled, 0));
    for (const [status, count] of Object.entries(orders.by_status || {})) {
      add(status, num(count, 0));
    }
    for (const [mode, count] of Object.entries(orders.by_mode || {})) {
      add(mode, num(count, 0));
    }

    renderTable(
      $("paOrders"),
      ["Time", "Symbol", "Action", "Side", { label: "Qty", cls: "num" }, { label: "Price", cls: "num" }, { label: "Notional", cls: "num" }, "Status", "Mode", "Reason"],
      orders.recent || [],
      "No orders recorded yet.",
      (row, tr) => {
        tr.append(cell(fmtTime(row.filled_at || row.created_at), "mono dim"));
        tr.append(cell(row.symbol, "mono"));
        tr.append(cell(row.action || "-", "mono dim"));
        const side = cell("");
        side.append(pill(row.side || "-", row.side === "buy" ? "buy" : "sell"));
        tr.append(side);
        tr.append(cell(qty(row.quantity), "num"));
        tr.append(cell(price(row.price), "num"));
        tr.append(cell(plainMoney(row.notional), "num"));
        const status = cell("");
        status.append(pill(row.status || "-", ""));
        tr.append(status);
        const mode = cell("");
        mode.append(pill(row.execution_mode || "paper", ""));
        tr.append(mode);
        tr.append(cell(row.reason || "-", "grow dim"));
      },
      100
    );
  }

  // --- Events --------------------------------------------------------------

  $("paLoginForm").addEventListener("submit", async (event) => {
    event.preventDefault();
    const errorBox = $("paLoginError");
    errorBox.hidden = true;
    const email = $("paEmail").value.trim();
    const password = $("paPassword").value;
    if (!email || !password) {
      errorBox.textContent = "Email and password are required.";
      errorBox.hidden = false;
      return;
    }
    const button = $("paLoginBtn");
    button.disabled = true;
    button.textContent = "Signing in...";
    try {
      const body = await call("/auth/login", {
        method: "POST",
        skipAuth: true,
        body: JSON.stringify({ email, password }),
      });
      localStorage.setItem(TOKEN_KEY, body.token);
      $("paPassword").value = "";
      button.textContent = "Sign in";
      await boot();
    } catch (err) {
      errorBox.textContent = err.message || "Sign in failed.";
      errorBox.hidden = false;
      button.textContent = "Sign in";
    } finally {
      button.disabled = false;
    }
  });

  $("paSwitch").addEventListener("click", () => {
    localStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(BOT_KEY);
    state.data = null;
    state.bots = [];
    $("paPassword").value = "";
    setBadge("Sign in required", "off");
    showGate("Operator sign-in", DEFAULT_GATE_NOTE, false);
  });

  $("paBot").addEventListener("change", () => {
    const id = $("paBot").value;
    if (!id) return;
    localStorage.setItem(BOT_KEY, id);
    state.deriv.botId = null;
    state.deriv.loaded = false;
    loadPerformance(id);
  });

  $("paRefresh").addEventListener("click", () => {
    state.deriv.botId = null;
    state.deriv.loaded = false;
    if (state.data && state.data.bot && state.data.bot.id) {
      loadPerformance(state.data.bot.id);
    } else {
      boot();
    }
  });

  $("paActiveBot").addEventListener("change", async () => {
    const select = $("paActiveBot");
    const msg = $("paActiveBotMsg");
    const id = select.value;
    if (!id) {
      if (msg) msg.textContent = "Choose a persisted bot to auto-trade.";
      renderActiveBotOptions(state.bots, state.activeBotId);
      return;
    }
    select.disabled = true;
    if (msg) msg.textContent = "Saving active auto-trade bot…";
    try {
      const res = await call("/platform/algo/active-bot", {
        method: "POST",
        body: JSON.stringify({ bot_id: id }),
      });
      state.activeBotId = (res && res.active_bot_id) || id;
      const bot = (res && res.bot) || {};
      if (msg) {
        msg.textContent = `Active auto-trade bot: ${bot.name || id} · ${bot.venue || "-"} · ${
          bot.status || "-"
        }.`;
      }
      await refreshStatusAndSelect(id);
    } catch (err) {
      if (msg) msg.textContent = err.message || "Could not set active bot";
      renderActiveBotOptions(state.bots, state.activeBotId);
    } finally {
      select.disabled = false;
    }
  });

  initDerivAccountEvents();

  setInterval(() => {
    if (document.hidden || !token() || !state.data || state.loading) return;
    const id = state.data.bot && state.data.bot.id;
    if (id) loadPerformance(id);
  }, 30000);

  boot();
})();

// --- Self-backtest / edge search --------------------------------------------
//
// The search now runs as a background job: POST starts it and returns a job_id,
// then this block polls the job every ~700ms and shows the phase, a progress
// bar, the elapsed time, and a Cancel button that asks the server to stop.
(function () {
  const btn = document.getElementById('paRunSearch');
  const out = document.getElementById('paSearchResult');
  const stats = document.getElementById('paSearchStats');
  const progress = document.getElementById('paSearchProgress');
  const phaseEl = document.getElementById('paSearchPhase');
  const countEl = document.getElementById('paSearchCount');
  const barEl = document.getElementById('paSearchBar');
  if (!btn || !out) return;

  const PHASE_TEXT = {
    loading_candles: 'Loading stored candles',
    preparing_reports: 'Computing slave reports',
    evaluating_candidates: 'Backtesting candidates',
    done: 'Done',
  };

  // The active job, or null when idle.
  let active = null;

  function authHeaders() {
    const t = localStorage.getItem('atp.token') || '';
    return t ? { Authorization: 'Bearer ' + t } : {};
  }

  async function readBody(res) {
    const text = await res.text();
    try {
      return text ? JSON.parse(text) : {};
    } catch (_) {
      return {};
    }
  }

  function errorText(body) {
    return (body && body.error && (body.error.message || body.error.code))
      || body.message || body.code || JSON.stringify(body);
  }

  function setProgress(shown, phase, done, total, startedAt) {
    if (!progress) return;
    progress.hidden = !shown;
    if (!shown) return;
    const elapsed = Math.max(0, Math.round((Date.now() - (startedAt || Date.now())) / 1000));
    const pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
    if (phaseEl) phaseEl.textContent = (PHASE_TEXT[phase] || phase || 'Working') + '\u2026';
    if (barEl) barEl.style.width = pct + '%';
    if (countEl) {
      const parts = [];
      if (total > 0) parts.push(done + ' / ' + total + ' (' + pct + '%)');
      parts.push(elapsed + 's elapsed');
      countEl.textContent = parts.join(' \u00b7 ');
    }
  }

  function clearTimers(job) {
    if (job.timer) clearTimeout(job.timer);
    if (job.ticker) clearInterval(job.ticker);
    job.timer = null;
    job.ticker = null;
  }

  function resetButton() {
    btn.disabled = false;
    btn.textContent = 'Run edge search';
  }

  function finish(job, kind, message, result) {
    if (active !== job) return;
    clearTimers(job);
    active = null;
    resetButton();
    setProgress(false, '', 0, 0, job.startedAt);
    if (kind === 'ok') {
      renderResult(result || {});
    } else if (kind === 'cancelled') {
      out.replaceChildren(makeEl('div', 'pa-empty', 'Search cancelled.'));
    } else {
      out.replaceChildren(makeEl('div', 'pa-empty', 'Search failed: ' + (message || 'Unknown error.')));
    }
  }

  function makeEl(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function fmtSignedPct(value, digits) {
    const n = Number(value);
    if (!Number.isFinite(n)) return '-';
    return (n >= 0 ? '+' : '') + n.toFixed(digits == null ? 2 : digits) + '%';
  }

  function fmtPct(value, digits) {
    const n = Number(value);
    if (!Number.isFinite(n)) return '-';
    return n.toFixed(digits == null ? 2 : digits) + '%';
  }

  function fmtNum(value, digits) {
    const n = Number(value);
    return Number.isFinite(n) ? n.toFixed(digits == null ? 2 : digits) : '-';
  }

  function topRows(body) {
    if (Array.isArray(body.top) && body.top.length) {
      return body.top.map((r) => ({
        name: r.name || '-',
        objective: r.objective,
        net_return_pct: r.net_return_pct,
        max_dd_pct: r.max_dd_pct,
        win_rate_pct: r.win_rate_pct,
        trades: r.trades,
        train_obj: r.train_obj,
        holdout_obj: r.holdout_obj,
        slaves: r.slaves,
      }));
    }
    return (body.ranked || []).map((r) => ({
      name: r.candidate?.name || '-',
      objective: r.combined?.objective_score,
      net_return_pct: r.combined?.net_return_pct,
      max_dd_pct: r.combined?.max_drawdown_pct,
      win_rate_pct: r.combined?.win_rate_pct,
      trades: r.combined?.closed_trades,
      train_obj: r.train?.objective_score,
      holdout_obj: r.holdout?.objective_score,
      slaves: r.candidate?.slave_ids?.length,
    }));
  }

  function renderResult(body) {
    const best = body.best || null;
    const rows = topRows(body);
    const warnings = Array.isArray(body.warnings) ? body.warnings : [];
    if (stats) {
      stats.replaceChildren();
      const items = [
        ['Evaluated', body.evaluated ?? 0],
        ['Best', best ? best.name : (rows[0] ? rows[0].name : '-')],
      ];
      for (const [k, v] of items) stats.append(makeEl('span', 'pa-pill', k + ': ' + v));
    }
    out.replaceChildren();

    if (!best && rows.length === 0) {
      out.append(makeEl('div', 'pa-empty', 'The search finished without candidates.'));
      return;
    }

    const bestName = best ? best.name : rows[0].name;
    const net = best ? Number(best.net_return_pct) : NaN;
    const hero = makeEl('div', 'pa-searchHero');
    const heroHead = makeEl('div', 'pa-searchHero__head');
    const heroTitle = makeEl('div');
    heroTitle.append(makeEl('div', 'pa-searchHero__eyebrow', 'Best candidate'));
    heroTitle.append(makeEl('div', 'pa-searchHero__name', bestName));
    heroHead.append(heroTitle);
    if (Number.isFinite(net)) {
      heroHead.append(makeEl(
        'span',
        'pa-pill ' + (net >= 0 ? 'ok' : 'failed'),
        net >= 0 ? 'positive net return' : 'negative net return'
      ));
    }
    hero.append(heroHead);

    if (Number.isFinite(net) && net < 0) {
      hero.append(makeEl(
        'div',
        'pa-searchCaveat',
        'No candidate showed a positive net return. The best row is the least bad result over this sample; it is not a winning edge.'
      ));
    }

    if (best) {
      const kpis = makeEl('div', 'pa-searchKpis');
      const addKpi = (label, value, sub, tone) => {
        const card = makeEl('div', 'pa-searchKpi');
        card.append(makeEl('div', 'pa-searchKpi__label', label));
        card.append(makeEl('div', 'pa-searchKpi__value' + (tone ? ' ' + tone : ''), value));
        if (sub) card.append(makeEl('div', 'pa-searchKpi__sub', sub));
        kpis.append(card);
      };
      addKpi('Net return', fmtSignedPct(best.net_return_pct), 'after fees and slippage', Number(best.net_return_pct) >= 0 ? 'up' : 'down');
      addKpi('Max drawdown', fmtPct(best.max_drawdown_pct), 'peak to trough');
      addKpi('Win rate', fmtPct(best.win_rate_pct, 1), (best.trades ?? '-') + ' closed trades');
      addKpi('Objective', fmtNum(best.objective_score), 'combined score');
      addKpi('Train / holdout', fmtNum(best.train_objective_score) + ' / ' + fmtNum(best.holdout_objective_score), 'split scores');
      hero.append(kpis);
    }
    out.append(hero);

    if (best && (best.fusion || best.execution || Array.isArray(best.slave_ids))) {
      const panel = makeEl('div', 'pa-searchPanel');
      panel.append(makeEl('div', 'pa-searchPanel__title', 'Best candidate settings'));
      const settings = makeEl('div', 'pa-searchSettings');
      const addGroup = (title, pairs) => {
        const group = makeEl('div', 'pa-searchGroup');
        group.append(makeEl('div', 'pa-searchGroup__title', title));
        const dl = makeEl('dl', 'pa-searchDl');
        for (const [k, v] of pairs) {
          if (v === undefined || v === null) continue;
          dl.append(makeEl('dt', null, k));
          dl.append(makeEl('dd', null, v));
        }
        group.append(dl);
        settings.append(group);
      };
      const f = best.fusion || {};
      if (best.fusion) {
        addGroup('Fusion', [
          ['Threshold', fmtNum(f.threshold)],
          ['Min voting sources', f.min_voting_sources],
          ['Quorum model / concept / orderflow', [f.quorum?.model ?? 0, f.quorum?.concept ?? 0, f.quorum?.orderflow ?? 0].join(' / ')],
          ['Weights model / concept / setup / orderflow', [fmtNum(f.weights?.model), fmtNum(f.weights?.concept), fmtNum(f.weights?.setup), fmtNum(f.weights?.orderflow)].join(' / ')],
          ['Lower-timeframe trigger', f.require_ltf_trigger ? 'required (min ' + fmtNum(f.min_ltf_trigger_strength) + ')' : 'not required'],
        ]);
      }
      const e = best.execution || {};
      const ex = e.execution || {};
      const risk = e.risk || {};
      if (best.execution) {
        addGroup('Execution', [
          ['Stop / target', fmtNum(ex.default_stop_pct) + '% / ' + fmtNum(ex.default_target_pct) + '%'],
          ['Fee / slippage', fmtNum(ex.fee_bps) + ' / ' + fmtNum(ex.slippage_bps) + ' bps'],
          ['Capital', e.capital != null ? Number(e.capital).toLocaleString() : undefined],
        ]);
        addGroup('Risk', [
          ['Max position', fmtNum(risk.max_position_pct) + '%'],
          ['Max open positions', risk.max_open_positions],
          ['Max daily loss', fmtNum(risk.max_daily_loss_pct) + '%'],
          ['Symbol cooldown', risk.symbol_cooldown_sec != null ? risk.symbol_cooldown_sec + 's' : undefined],
          ['Require data quality', risk.require_data_quality ? 'yes' : 'no'],
        ]);
      }
      panel.append(settings);
      if (Array.isArray(best.slave_ids) && best.slave_ids.length) {
        const details = makeEl('details', 'pa-searchSlaves');
        details.append(makeEl('summary', null, best.slave_ids.length + ' slaves in this candidate'));
        const chips = makeEl('div', 'pa-searchChips');
        for (const id of best.slave_ids) chips.append(makeEl('span', 'pa-searchChip', id));
        details.append(chips);
        panel.append(details);
      }
      out.append(panel);
    }

    if (rows.length) {
      const panel = makeEl('div', 'pa-searchPanel');
      panel.append(makeEl('div', 'pa-searchPanel__title', 'Ranked candidates (' + rows.length + ')'));
      const wrap = makeEl('div', 'pa-scroll');
      const table = makeEl('table', 'pa-table pa-searchTable');
      const thead = document.createElement('thead');
      const headRow = document.createElement('tr');
      for (const label of ['#', 'Candidate', 'Objective', 'Net return', 'Max DD', 'Win rate', 'Trades', 'Train obj', 'Holdout obj', 'Slaves']) {
        headRow.append(makeEl('th', label === '#' || ["Objective","Net return","Max DD","Win rate","Trades","Train obj","Holdout obj","Slaves"].includes(label) ? 'num' : null, label));
      }
      thead.append(headRow);
      table.append(thead);
      const tbody = document.createElement('tbody');
      rows.forEach((r, idx) => {
        const tr = document.createElement('tr');
        if (r.name === bestName) tr.className = 'pa-searchBestRow';
        tr.append(makeEl('td', 'num', idx + 1));
        tr.append(makeEl('td', 'mono', r.name));
        tr.append(makeEl('td', 'num', fmtNum(r.objective)));
        tr.append(makeEl('td', 'num ' + (Number(r.net_return_pct) >= 0 ? 'up' : 'down'), fmtSignedPct(r.net_return_pct)));
        tr.append(makeEl('td', 'num', fmtPct(r.max_dd_pct)));
        tr.append(makeEl('td', 'num', fmtPct(r.win_rate_pct, 1)));
        tr.append(makeEl('td', 'num', r.trades ?? '-'));
        tr.append(makeEl('td', 'num', fmtNum(r.train_obj)));
        tr.append(makeEl('td', 'num', fmtNum(r.holdout_obj)));
        tr.append(makeEl('td', 'num', r.slaves ?? '-'));
        tbody.append(tr);
      });
      table.append(tbody);
      wrap.append(table);
      panel.append(wrap);
      out.append(panel);
    }

    if (warnings.length) {
      const box = makeEl('div', 'pa-searchWarnings');
      box.append(makeEl('div', 'pa-searchWarnings__title', 'Warnings'));
      for (const w of warnings) box.append(makeEl('div', 'pa-searchWarnings__item', w));
      out.append(box);
    }
  }

  async function poll(job) {
    if (active !== job) return;
    try {
      const res = await fetch('/platform/algo/backtest/search/' + encodeURIComponent(job.jobId), {
        headers: authHeaders(),
      });
      const body = await readBody(res);
      if (active !== job) return;
      if (!res.ok) {
        finish(job, 'error', errorText(body));
        return;
      }
      job.phase = body.phase;
      job.done = body.done || 0;
      job.total = body.total || 0;
      setProgress(true, job.phase, job.done, job.total, job.startedAt);
      if (body.status === 'ok') {
        finish(job, 'ok', null, body.result || {});
        return;
      }
      if (body.status === 'error') {
        finish(job, 'error', body.error || 'Search failed.');
        return;
      }
      if (body.status === 'cancelled') {
        finish(job, 'cancelled');
        return;
      }
      job.timer = setTimeout(() => poll(job), 700);
    } catch (e) {
      finish(job, 'error', e && e.message ? e.message : String(e));
    }
  }

  async function cancelActive() {
    const job = active;
    if (!job) return;
    job.cancelling = true;
    btn.disabled = true;
    btn.textContent = 'Cancelling\u2026';
    if (job.jobId) {
      try {
        await fetch('/platform/algo/backtest/search/' + encodeURIComponent(job.jobId) + '/cancel', {
          method: 'POST',
          headers: authHeaders(),
        });
      } catch (_) {
        // The poller will stop on its own if the job is gone.
      }
    }
    // Stop polling now even if the server has not noticed the cancel yet.
    finish(job, 'cancelled');
  }

  btn.addEventListener('click', async () => {
    if (active) {
      await cancelActive();
      return;
    }
    const job = {
      jobId: null,
      phase: 'loading_candles',
      done: 0,
      total: 0,
      startedAt: Date.now(),
      timer: null,
      ticker: null,
      cancelling: false,
    };
    active = job;
    btn.disabled = true;
    btn.textContent = 'Starting\u2026';
    if (stats) stats.replaceChildren();
    out.replaceChildren(makeEl('div', 'pa-empty', 'Starting deterministic backtest search over stored candles\u2026'));
    setProgress(true, job.phase, 0, 0, job.startedAt);
    job.ticker = setInterval(() => {
      if (active === job) setProgress(true, job.phase, job.done, job.total, job.startedAt);
    }, 500);

    try {
      const res = await fetch('/platform/algo/backtest/search', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...authHeaders() },
        body: JSON.stringify({ lookback_bars: 400, max_candidates: 18, min_completed_candles: 30, train_fraction: 0.7 }),
      });
      const body = await readBody(res);
      if (active !== job) return;
      if (!res.ok) {
        finish(job, 'error', errorText(body));
        return;
      }
      if (body.job_id) {
        job.jobId = body.job_id;
        btn.disabled = false;
        btn.textContent = 'Cancel search';
        out.replaceChildren(makeEl('div', 'pa-empty', 'Search is running in the background. You can close this tab; the result is kept for 30 minutes.'));
        poll(job);
        return;
      }
      // Older server: the POST answered with the final result directly.
      finish(job, 'ok', null, body);
    } catch (e) {
      finish(job, 'error', e && e.message ? e.message : String(e));
    }
  });
})();


(function () {
  "use strict";
  const el = id => document.getElementById(id);
  if (!el("paResearchSymbols")) return;
  let active = null;
  const headers = () => {
    const token = localStorage.getItem("atp.token") || "";
    return { "Content-Type": "application/json", ...(token ? { Authorization: "Bearer " + token } : {}) };
  };
  const output = el("paResearchResult");
  const controls = [el("paSymbolBacktest"), el("paSymbolTrain"), el("paPortfolioBacktest")];
  const cancel = el("paResearchCancel");
  function busy(value) {
    controls.forEach(b => { b.disabled = value; });
    cancel.disabled = !value;
  }
  async function request(path, body) {
    const res = await fetch(path, { method: body === undefined ? "GET" : "POST", headers: headers(),
      ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
    const data = await res.json();
    if (!res.ok) throw new Error(data.message || data.error || "Request failed (" + res.status + ")");
    return data;
  }
  function render(job) {
    output.textContent = job.status + " · " + job.done + "/" + job.total +
      (job.current_symbol ? " · " + job.current_symbol : "") + "\n" +
      JSON.stringify(job.results, null, 2);
    output.style.whiteSpace = "pre-wrap";
  }
  async function poll(id) {
    while (active === id) {
      await new Promise(resolve => setTimeout(resolve, 1000));
      if (active !== id) return;
      try {
        const job = await request("/platform/algo/jobs/" + encodeURIComponent(id));
        render(job);
        if (job.finished_at_ns != null) { active = null; busy(false); return; }
      } catch (error) {
        output.textContent = error.message;
        active = null; busy(false); return;
      }
    }
  }
  async function start(kind) {
    if (active) return;
    const symbols = el("paResearchSymbols").value.split(",").map(s => s.trim()).filter(Boolean);
    const timeframe = el("paResearchTimeframe").value;
    const bars = Number(el("paResearchBars").value);
    if (!symbols.length || !Number.isInteger(bars) || bars < 80 || bars > 5000) {
      output.textContent = "Enter symbols and a bar count between 80 and 5000."; return;
    }
    busy(true);
    try {
      const ladder = ["4h", "1h", "15m", "5m"];
      const index = ladder.indexOf(timeframe);
      const selectedLadder = index >= 0 ? ladder.slice(0, index + 1) : ["1w", "3d", "1d"];
      const body = kind === "train" ? { symbols, timeframe, lookback_bars: bars } :
        { symbols, ladder: selectedLadder.join(","), lookback_bars: bars };
      if (el("paNeuralModel").value) {
        const model = el("paNeuralModel").value;
        const epochs = Number(el("paNeuralEpochs").value);
        if (!Number.isInteger(epochs) || epochs < 1 || epochs > 30) {
          throw new Error("Neural epochs must be between 1 and 30.");
        }
        body.neural_architectures = model === "all" ? ["cnn", "transformer", "vae", "lstm", "gru", "s4", "s4d", "mamba", "jepa", "deep_clustering", "anomaly", "ohlc_encoder", "deeplob"] : [model];
        body.neural_epochs = epochs;
        if (kind === "backtest") {
          const cost = Number(el("paNeuralCost").value);
          if (!Number.isFinite(cost) || cost < 0 || cost > 1000) throw new Error("Cost must be between 0 and 1000 bps.");
          body.neural_cost_bps = cost;
        }
      }
      if (kind !== "train") {
        const mode = el("paNeuralReplay").value;
        const neuralVote = el("paNeuralVote").checked;
        const kronosVote = el("paKronosVote").checked;
        if ((mode || neuralVote || kronosVote) && kind !== "portfolio") {
          throw new Error("Use Backtest portfolio for neural portfolio replay.");
        }
        if ((mode || neuralVote) && !body.neural_architectures?.length) throw new Error("Select a neural model for replay.");
        if (neuralVote && !mode) throw new Error("Select a neural replay mode before enabling votes.");
        if (mode) body.neural_replay_mode = mode;
        if (neuralVote) body.neural_vote_enabled = true;
        if (kronosVote) body.kronos_vote_enabled = true;
      }
      const path = kind === "train" ? "/platform/algo/train" : kind === "portfolio"
        ? "/platform/algo/backtest/portfolio" : "/platform/algo/backtest/by-symbol";
      const job = await request(path, body);
      active = job.id; render(job); poll(job.id);
    } catch (error) { output.textContent = error.message; busy(false); }
  }
  controls[0].addEventListener("click", () => start("backtest"));
  controls[1].addEventListener("click", () => start("train"));
  controls[2].addEventListener("click", () => start("portfolio"));
  el("paNeuralModel").addEventListener("change", async () => {
    const status = el("paNeuralStatus");
    if (!el("paNeuralModel").value) { status.textContent = "Baseline only."; return; }
    status.textContent = "Checking neural worker…";
    try {
      const data = await request("/platform/algo/models");
      const health = data.neural_health || {};
      status.textContent = health.status === "ok"
        ? "Neural worker online · " + health.details.device + (health.details.training_busy ? " · training" : " · idle")
        : "Neural worker: " + (health.status || "unavailable");
    } catch (error) { status.textContent = "Worker status unavailable: " + error.message; }
  });
  cancel.addEventListener("click", async () => {
    if (!active) return;
    try { await request("/platform/algo/jobs/" + encodeURIComponent(active) + "/cancel", {}); }
    catch (error) { output.textContent = error.message; }
  });
})();
