/* Symbol Rooms — one public chat per symbol (docs/26). */
(function () {
  "use strict";

  const TOKEN_KEY = "atp.token";
  const $ = (id) => document.getElementById(id);

  const state = {
    symbol: "",
    me: null,
    joined: false,
    socket: null,
    seen: new Set(),
    symbols: [],
    demo: false,
  };

  /* ---- Demo mode ----------------------------------------------------------
   * When the gateway runs without a database (for example a local machine with
   * no Postgres), the room routes answer 503. This page then keeps working
   * against a browser-local transcript so the room UI can still be reviewed.
   * It is always labelled: the top bar says "Demo mode" and the messages live
   * only in this browser.
   */
  const DEMO_ME = "demo-me-0000-0000-000000000000";
  const DEMO_KEY = (symbol) => "symchat.demo." + symbol;

  function demoStore(symbol) {
    try {
      const saved = JSON.parse(localStorage.getItem(DEMO_KEY(symbol)) || "null");
      if (saved && Array.isArray(saved.messages)) return saved;
    } catch (_) { /* fall through to the seed */ }
    const now = Date.now() * 1e6;
    const minute = 60 * 1e9;
    const seed = {
      advocates: [
        { user_id: "a1b2c3d4-0000-0000-0000-000000000000", joined_at: now - 9 * minute },
        { user_id: "e5f6a7b8-0000-0000-0000-000000000000", joined_at: now - 6 * minute },
      ],
      messages: [
        { user_id: "a1b2c3d4-0000-0000-0000-000000000000", content: `${symbol} swept the previous day high and reclaimed it. Watching for continuation above the sweep wick.`, sent_at: now - 8 * minute },
        { user_id: "e5f6a7b8-0000-0000-0000-000000000000", content: "Delta turned positive on the reclaim candle. POC sits just below at the sweep low.", sent_at: now - 5 * minute },
        { user_id: "a1b2c3d4-0000-0000-0000-000000000000", content: `signal ${symbol} LONG 1d 4h sweep + reclaim · entry 103250 · stop 102910 · target 104600 · R:R 3.9`, sent_at: now - 2 * minute },
      ],
      joined: false,
    };
    localStorage.setItem(DEMO_KEY(symbol), JSON.stringify(seed));
    return seed;
  }

  function demoSave(symbol, store) {
    localStorage.setItem(DEMO_KEY(symbol), JSON.stringify(store));
  }

  function enterDemo() {
    if (state.demo) return;
    state.demo = true;
    const pill = document.createElement("span");
    pill.className = "sc-pill on";
    pill.id = "demoPill";
    pill.title = "The gateway has no database connection. Rooms are stored in this browser only.";
    pill.innerHTML = '<span class="sc-dot"></span>Demo mode · database offline';
    if (!$("demoPill")) document.querySelector(".sc-top").insertBefore(pill, $("tgPill"));
  }

  function demoRespond(path, options) {
    const method = (options.method || "GET").toUpperCase();
    const room = path.match(/^\/symbol-rooms\/([^/]+)\/(advocates|messages|join|leave|broadcast)/);
    if (path === "/auth/me" || path === "/auth/login" || path === "/auth/register") {
      enterDemo();
      return { id: DEMO_ME, email: "demo@local" };
    }
    if (!room) throw new Error("Demo mode: this route needs the database.");
    const symbol = decodeURIComponent(room[1]).toUpperCase();
    const action = room[2];
    const store = demoStore(symbol);
    enterDemo();
    if (action === "advocates" && method === "GET") {
      const list = store.advocates.slice();
      if (store.joined) list.push({ user_id: DEMO_ME, joined_at: Date.now() * 1e6 });
      return list;
    }
    if (action === "messages" && method === "GET") return store.messages.slice(-100);
    if (action === "join" && method === "POST") {
      if (!store.joined) {
        store.joined = true;
        const body = JSON.parse(options.body || "{}");
        if (body.first_message) {
          store.messages.push({ user_id: DEMO_ME, content: body.first_message, sent_at: Date.now() * 1e6 });
        }
        demoSave(symbol, store);
      }
      return { workspace_id: "demo-workspace", symbol, joined_at: Date.now() * 1e6 };
    }
    if (action === "leave" && method === "POST") {
      store.joined = false;
      demoSave(symbol, store);
      return { symbol };
    }
    if (action === "broadcast" && method === "POST") {
      if (!store.joined) throw new Error("join the symbol room before you broadcast in it");
      const body = JSON.parse(options.body || "{}");
      const sent_at = Date.now() * 1e6;
      store.messages.push({ user_id: DEMO_ME, content: body.content, sent_at });
      demoSave(symbol, store);
      // Replay it to the page the way the WebSocket would.
      setTimeout(() => appendMessage({ user_id: DEMO_ME, symbol, content: body.content, sent_at }), 0);
      return { symbol, sent_at };
    }
    throw new Error("Demo mode: this action is not available offline.");
  }

  const token = () => localStorage.getItem(TOKEN_KEY) || "";
  const shortId = (id) => String(id || "").replace(/-/g, "").slice(0, 6);
  const handle = (id) => "Trader-" + shortId(id);
  const esc = (value) => String(value == null ? "" : value);

  function toast(text) {
    const node = $("toast");
    node.textContent = text;
    node.hidden = false;
    clearTimeout(toast._t);
    toast._t = setTimeout(() => (node.hidden = true), 2600);
  }

  async function api(path, options = {}) {
    const headers = Object.assign({ "content-type": "application/json" }, options.headers || {});
    if (token()) headers.authorization = "Bearer " + token();
    let response;
    try {
      response = await fetch(path, Object.assign({}, options, { headers }));
    } catch (_) {
      return demoRespond(path, options);
    }
    if (response.status === 503 && path !== "/symbols") {
      return demoRespond(path, options);
    }
    const text = await response.text();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch (_) { body = null; }
    if (!response.ok) {
      const message = (body && body.error && body.error.message) || body && body.message || `Request failed (${response.status})`;
      throw new Error(message);
    }
    return body;
  }

  /* ---- Session ----------------------------------------------------------- */

  function renderAuth() {
    const body = $("authBody");
    body.replaceChildren();
    if (state.me && state.demo) {
      const note = document.createElement("p");
      note.className = "sc-muted";
      note.textContent = "Demo session. No database is connected, so rooms live in this browser only.";
      body.append(note);
      return;
    }
    if (state.me) {
      const who = document.createElement("div");
      who.className = "sc-session-who";
      who.innerHTML = `<span class="sc-advocate-avatar">${esc(state.me.email.slice(0, 2))}</span><span>${esc(state.me.email)}</span>`;
      const out = document.createElement("button");
      out.className = "sc-btn sc-btn--ghost";
      out.type = "button";
      out.textContent = "Sign out";
      out.addEventListener("click", () => {
        localStorage.removeItem(TOKEN_KEY);
        state.me = null;
        state.joined = false;
        renderAuth();
        syncRoomState();
      });
      body.append(who, out);
      return;
    }
    const form = document.createElement("form");
    form.innerHTML = `
      <label>Email<input id="authEmail" type="email" autocomplete="username" placeholder="you@example.com" /></label>
      <label>Password<input id="authPassword" type="password" autocomplete="current-password" placeholder="At least 8 characters" /></label>
      <p class="sc-error" id="authError"></p>
      <button type="submit" class="sc-btn sc-btn--primary">Sign in</button>
      <button type="button" class="sc-btn sc-btn--ghost" id="authRegister">Create account</button>`;
    const submit = async (mode) => {
      const email = form.querySelector("#authEmail").value.trim();
      const password = form.querySelector("#authPassword").value;
      const error = form.querySelector("#authError");
      error.textContent = "";
      try {
        const session = await api("/auth/" + mode, {
          method: "POST",
          body: JSON.stringify({ email, password }),
        });
        if (session && session.token) localStorage.setItem(TOKEN_KEY, session.token);
        state.me = (session && session.user) || session;
        renderAuth();
        await refreshRoom();
        toast(mode === "register" ? "Account created" : "Signed in");
      } catch (err) {
        error.textContent = err.message;
      }
    };
    form.addEventListener("submit", (event) => { event.preventDefault(); submit("login"); });
    form.querySelector("#authRegister").addEventListener("click", () => submit("register"));
    body.append(form);
  }

  async function checkSession() {
    if (!token()) { state.me = null; renderAuth(); return; }
    try {
      state.me = await api("/auth/me");
    } catch (_) {
      localStorage.removeItem(TOKEN_KEY);
      state.me = null;
    }
    renderAuth();
  }

  /* ---- Symbols ----------------------------------------------------------- */

  async function loadSymbols() {
    let names = [];
    try {
      const rows = await api("/symbols");
      names = (rows || []).map((row) => (typeof row === "string" ? row : row.symbol)).filter(Boolean);
    } catch (_) {
      names = ["BTCUSDT", "ETHUSDT", "SOLUSDT"];
    }
    const preferred = ["BTCUSDT", "ETHUSDT", "SOLUSDT", "BNBUSDT", "XRPUSDT"];
    names = names.filter((n) => !n.includes(":")).slice(0, 40);
    names.sort((a, b) => {
      const ai = preferred.indexOf(a), bi = preferred.indexOf(b);
      if (ai !== -1 || bi !== -1) return (ai === -1 ? 99 : ai) - (bi === -1 ? 99 : bi);
      return a.localeCompare(b);
    });
    state.symbols = names;
    renderSymbols();
    if (!state.symbol && names.length) selectSymbol(names[0]);
  }

  function renderSymbols() {
    const list = $("symbolList");
    list.replaceChildren();
    $("symbolCount").textContent = state.symbols.length ? String(state.symbols.length) : "";
    if (!state.symbols.length) {
      const empty = document.createElement("p");
      empty.className = "sc-empty";
      empty.textContent = "No symbols yet. Add one below.";
      list.append(empty);
      return;
    }
    for (const name of state.symbols) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "sc-symbol";
      button.setAttribute("aria-current", String(name === state.symbol));
      button.innerHTML = `<span class="sc-symbol-avatar">${esc(name.slice(0, 1))}</span>
        <span class="sc-symbol-name">${esc(name)}</span>
        <span class="sc-symbol-badge">room</span>`;
      button.addEventListener("click", () => selectSymbol(name));
      list.append(button);
    }
  }

  /* ---- Room -------------------------------------------------------------- */

  async function selectSymbol(symbol) {
    state.symbol = symbol.toUpperCase();
    state.seen = new Set();
    state.joined = false;
    renderSymbols();
    $("roomSymbol").textContent = state.symbol;
    $("roomMeta").textContent = "public room";
    $("tgPreviewSymbol").textContent = `[${state.symbol}]`;
    $("messages").replaceChildren(welcomeCard());
    closeSocket();
    syncRoomState();
    await refreshRoom();
    openSocket();
  }

  function welcomeCard() {
    const node = document.createElement("div");
    node.className = "sc-welcome";
    node.innerHTML = `<div class="sc-welcome-mark">#</div>
      <h2 id="welcomeTitle">${esc(state.symbol)} room</h2>
      <p id="welcomeText">No messages yet. Join the room and start the discussion on ${esc(state.symbol)}.</p>`;
    return node;
  }

  async function refreshRoom() {
    if (!state.symbol) return;
    await Promise.all([loadAdvocates(), loadHistory()]);
  }

  async function loadAdvocates() {
    const box = $("advocates");
    try {
      const rows = await api(`/symbol-rooms/${encodeURIComponent(state.symbol)}/advocates`);
      state.joined = Boolean(state.me && rows.some((row) => row.user_id === state.me.id));
      $("roomMeta").textContent = `${rows.length} advocate${rows.length === 1 ? "" : "s"}`;
      box.replaceChildren();
      if (!rows.length) {
        const empty = document.createElement("p");
        empty.className = "sc-muted";
        empty.textContent = "No one yet. Be the first.";
        box.append(empty);
      }
      for (const row of rows) {
        const mine = state.me && row.user_id === state.me.id;
        const item = document.createElement("div");
        item.className = "sc-advocate";
        item.innerHTML = `<span class="sc-advocate-avatar">${esc(shortId(row.user_id).slice(0, 2))}</span>
          <span>${esc(handle(row.user_id))}</span>
          ${mine ? '<span class="sc-advocate-you">you</span>' : ""}`;
        box.append(item);
      }
    } catch (err) {
      box.textContent = err.message;
    }
    syncRoomState();
  }

  async function loadHistory() {
    try {
      const rows = await api(`/symbol-rooms/${encodeURIComponent(state.symbol)}/messages?limit=100`);
      // Rebuild from the server's answer: the room is the source of truth, and
      // a message sent from this page must not vanish when the list refreshes.
      state.seen = new Set();
      const box = $("messages");
      box.replaceChildren(dayLabel("Recent"));
      for (const row of rows) appendMessage(row, { scroll: false });
      scrollToEnd();
    } catch (_) {
      /* history needs no session; a failure leaves the empty state */
    }
  }

  function dayLabel(text) {
    const node = document.createElement("div");
    node.className = "sc-day";
    node.textContent = text;
    return node;
  }

  function messageKey(row) {
    return `${row.user_id}|${row.sent_at}|${row.content}|${row.attachment ? row.attachment.length : 0}`;
  }

  function appendMessage(row, opts = {}) {
    const key = messageKey(row);
    if (state.seen.has(key)) return;
    state.seen.add(key);

    const box = $("messages");
    const welcome = box.querySelector(".sc-welcome");
    if (welcome) welcome.remove();

    const mine = state.me && row.user_id === state.me.id;
    const node = document.createElement("article");
    node.className = "sc-msg" + (mine ? " sc-msg--mine" : "");
    const content = String(row.content || "");
    const isSignal = /^signal\b/i.test(content.trim());
    const time = new Date(Number(row.sent_at) / 1e6);
    node.innerHTML = `
      <div class="sc-msg-avatar">${esc(shortId(row.user_id).slice(0, 2))}</div>
      <div class="sc-msg-body">
        <div class="sc-msg-head">
          <span class="sc-msg-author">${mine ? "you" : esc(handle(row.user_id))}</span>
          <span class="sc-msg-time">${isNaN(time) ? "" : time.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}</span>
        </div>
      </div>`;
    const body = node.querySelector(".sc-msg-body");
    if (row.attachment) {
      const image = document.createElement("img");
      image.className = "sc-msg-image";
      image.src = row.attachment;
      image.alt = mine ? "Your shared image" : `${handle(row.user_id)} shared an image`;
      image.loading = "lazy";
      body.append(image);
    }
    if (isSignal) {
      const tag = document.createElement("div");
      tag.className = "sc-signal-tag";
      tag.textContent = "SIGNAL → TELEGRAM";
      body.append(tag);
    }
    if (content.trim()) {
      const text = document.createElement("div");
      text.className = "sc-msg-text" + (isSignal ? " signal" : "");
      text.textContent = content;
      body.append(text);
    }
    box.append(node);
    if (opts.scroll !== false) scrollToEnd();
  }

  function scrollToEnd() {
    const box = $("messages");
    box.scrollTop = box.scrollHeight;
  }

  function syncRoomState() {
    const joined = state.joined;
    $("joinBtn").hidden = joined;
    $("leaveBtn").hidden = !joined;
    $("joinBtn").disabled = !state.me;
    $("input").disabled = !joined || !state.symbol;
    $("sendBtn").disabled = !joined || !state.symbol;
    $("composerHint").textContent = !state.me
      ? "Sign in to join a room and send messages."
      : joined
        ? `You are in ${state.symbol}. Messages starting with "signal" are marked for the Telegram bridge.`
        : `Join the ${state.symbol} room to send messages.`;
  }

  /* ---- Live socket ------------------------------------------------------- */

  function closeSocket() {
    if (state.socket) {
      state.socket.onclose = null;
      state.socket.close();
      state.socket = null;
    }
    setLive(false);
  }

  function setLive(on) {
    $("liveState").classList.toggle("on", on);
    $("liveLabel").textContent = on ? "live" : "offline";
  }

  function openSocket() {
    if (!state.symbol) return;
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    // A room socket is paid-only now: the handshake carries the token in the
    // query string, the same way the agent socket does.
    const auth = token() ? `?token=${encodeURIComponent(token())}` : "";
    const url = `${scheme}://${location.host}/ws/symbol-room/${encodeURIComponent(state.symbol)}${auth}`;
    const socket = new WebSocket(url);
    state.socket = socket;
    socket.onopen = () => setLive(true);
    socket.onclose = () => { if (state.socket === socket) setLive(false); };
    socket.onerror = () => setLive(false);
    socket.onmessage = (event) => {
      let frame;
      try { frame = JSON.parse(event.data); } catch (_) { return; }
      if (frame.type === "subscribed") {
        const history = frame.detail && frame.detail.history;
        if (history && history.length) {
          const box = $("messages");
          const welcome = box.querySelector(".sc-welcome");
          if (welcome) welcome.remove();
          for (const row of history) appendMessage(row, { scroll: false });
          scrollToEnd();
        }
      } else if (frame.type === "data" && frame.payload) {
        appendMessage(frame.payload);
      }
    };
  }

  /* ---- Join / leave / send ---------------------------------------------- */

  function openJoinModal() {
    if (!state.me) { toast("Sign in first"); return; }
    $("joinTitle").textContent = `Join #${state.symbol}`;
    $("joinWorkspace").value = `${state.symbol} room`;
    $("joinFirst").value = "";
    $("joinError").textContent = "";
    $("joinModal").hidden = false;
    $("joinFirst").focus();
  }

  async function submitJoin(event) {
    event.preventDefault();
    const error = $("joinError");
    error.textContent = "";
    try {
      await api(`/symbol-rooms/${encodeURIComponent(state.symbol)}/join`, {
        method: "POST",
        body: JSON.stringify({
          workspace_name: $("joinWorkspace").value.trim() || `${state.symbol} room`,
          first_message: $("joinFirst").value.trim() || `joined the ${state.symbol} room`,
        }),
      });
      $("joinModal").hidden = true;
      await refreshRoom();
      toast(`Joined #${state.symbol}`);
    } catch (err) {
      error.textContent = err.message;
    }
  }

  async function leave() {
    try {
      await api(`/symbol-rooms/${encodeURIComponent(state.symbol)}/leave`, { method: "POST" });
      await loadAdvocates();
      toast(`Left #${state.symbol}`);
    } catch (err) {
      toast(err.message);
    }
  }

  async function send(event) {
    event.preventDefault();
    const input = $("input");
    const content = input.value.trim();
    if (!content) return;
    input.disabled = true;
    $("sendBtn").disabled = true;
    try {
      await api(`/symbol-rooms/${encodeURIComponent(state.symbol)}/broadcast`, {
        method: "POST",
        body: JSON.stringify({ content }),
      });
      input.value = "";
      input.style.height = "auto";
      if (!state.socket || state.socket.readyState !== WebSocket.OPEN) {
        await loadHistory();
      }
    } catch (err) {
      toast(err.message);
    } finally {
      input.disabled = false;
      $("sendBtn").disabled = false;
      input.focus();
    }
  }

  /* ---- Wire -------------------------------------------------------------- */

  function init() {
    $("joinBtn").addEventListener("click", openJoinModal);
    $("leaveBtn").addEventListener("click", leave);
    $("composer").addEventListener("submit", send);
    $("joinForm").addEventListener("submit", submitJoin);
    $("joinCancel").addEventListener("click", () => { $("joinModal").hidden = true; });
    $("symbolAddForm").addEventListener("submit", (event) => {
      event.preventDefault();
      const name = $("symbolAddInput").value.trim().toUpperCase();
      if (!name) return;
      if (!state.symbols.includes(name)) state.symbols.unshift(name);
      $("symbolAddInput").value = "";
      selectSymbol(name);
    });
    $("input").addEventListener("input", (event) => {
      event.target.style.height = "auto";
      event.target.style.height = Math.min(140, event.target.scrollHeight) + "px";
    });
    $("input").addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        $("composer").requestSubmit();
      }
    });
    // Probe the room route first: when the gateway has no database it answers
    // 503, the page enters demo mode, and the demo session replaces sign-in so
    // the room can still be reviewed.
    api(`/symbol-rooms/BTCUSDT/advocates`)
      .catch(() => {})
      .then(() => {
        if (state.demo) {
          state.me = { id: DEMO_ME, email: "demo@local" };
          renderAuth();
          return loadSymbols();
        }
        return checkSession().then(loadSymbols);
      });
  }

  document.addEventListener("DOMContentLoaded", init);
})();
