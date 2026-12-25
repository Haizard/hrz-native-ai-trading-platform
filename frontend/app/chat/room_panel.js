/* Symbol room chat beside the chart (docs/26).
 *
 * The Room tab of the right inspector shows the one chat room for the symbol
 * of the active chart. Every room route is paid-only: when the server refuses
 * the plan (402) or `/billing/subscription` says `features.symbol_rooms` is
 * false, the panel shows the upgrade card instead of the composer. The server
 * is the authority; the flag only decides which card to paint first.
 *
 * A message may carry one image (a captured chart or a picked picture), sent
 * as a base64 data URL and stored with the message. The tab also shows market
 * news and upcoming events for the symbol, with a live countdown and a
 * browser-side reminder 15 minutes before each release.
 */
(function () {
  "use strict";

  const TOKEN_KEY = "atp.token";
  const REMINDER_KEY = "hrz.room.reminders";
  const REMIND_BEFORE_NS = 15 * 60 * 1e9;
  const MAX_IMAGE_EDGE = 1280;
  const MAX_IMAGE_CHARS = 2_300_000; // about 1.7 MB decoded, under the server's 2 MB cap
  const $ = (id) => document.getElementById(id);

  const state = {
    symbol: "",
    me: null,
    joined: false,
    paid: null, // null = not known yet, true = paid, false = free plan
    socket: null,
    seen: new Set(),
    readyFor: "",
    attachment: null,
    events: [],
    eventsAt: 0,
    news: [],
    newsLoaded: false,
  };

  const token = () => localStorage.getItem(TOKEN_KEY) || "";
  const shortId = (id) => String(id || "").replace(/-/g, "").slice(0, 6);
  const handle = (id) => "Trader-" + shortId(id);

  function activeSymbol() {
    const info = window.HRZApp && HRZApp.activePaneInfo ? HRZApp.activePaneInfo() : null;
    return String((info && info.symbol) || "").trim().toUpperCase();
  }

  function onRoomTab() {
    const shell = window.Shell && window.Shell.state ? window.Shell.state() : null;
    return Boolean(
      shell && shell.destination === "charts" && shell.inspectorTab === "room" && shell.inspectorOpen
    );
  }

  async function call(path, options = {}) {
    const headers = Object.assign({ "content-type": "application/json" }, options.headers || {});
    if (token()) headers.authorization = "Bearer " + token();
    let response;
    try {
      response = await fetch(path, Object.assign({}, options, { headers }));
    } catch (_) {
      const error = new Error("The server is not reachable.");
      error.status = 0;
      throw error;
    }
    const text = await response.text();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch (_) { body = null; }
    if (!response.ok) {
      const message =
        (body && body.error && body.error.message) ||
        (body && body.message) ||
        `Request failed (${response.status})`;
      const error = new Error(message);
      error.status = response.status;
      error.code = (body && body.error && body.error.code) || "";
      throw error;
    }
    return body;
  }

  /* ---- Painting ---------------------------------------------------------- */

  function showError(text) {
    const node = $("roomError");
    node.textContent = text;
    node.hidden = false;
  }

  function hideError() {
    const node = $("roomError");
    node.textContent = "";
    node.hidden = true;
  }

  function setLive(on) {
    $("roomLive").classList.toggle("on", Boolean(on));
    $("roomLiveLabel").textContent = on ? "live" : "offline";
  }

  function scrollToEnd() {
    const box = $("roomMessages");
    box.scrollTop = box.scrollHeight;
  }

  function clearMessages() {
    state.seen = new Set();
    $("roomMessages").replaceChildren();
  }

  function messageKey(row) {
    return `${row.user_id}|${row.sent_at}|${row.content}|${row.attachment ? row.attachment.length : 0}`;
  }

  function openLightbox(src, alt) {
    const overlay = document.createElement("div");
    overlay.className = "roomLightbox";
    overlay.setAttribute("role", "dialog");
    overlay.setAttribute("aria-label", "Shared image");
    const img = document.createElement("img");
    img.src = src;
    img.alt = alt || "Shared image";
    overlay.append(img);
    const close = () => overlay.remove();
    overlay.addEventListener("click", close);
    document.addEventListener("keydown", function onKey(event) {
      if (event.key === "Escape") {
        close();
        document.removeEventListener("keydown", onKey);
      }
    });
    document.body.append(overlay);
  }

  function appendMessage(row, opts = {}) {
    const key = messageKey(row);
    if (state.seen.has(key)) return;
    state.seen.add(key);

    const mine = state.me && row.user_id === state.me.id;
    const content = String(row.content || "");
    const isSignal = /^signal\b/i.test(content.trim());

    const article = document.createElement("article");
    article.className = "roomMsg" + (mine ? " roomMsg--mine" : "");

    const avatar = document.createElement("div");
    avatar.className = "roomMsgAvatar";
    avatar.textContent = shortId(row.user_id).slice(0, 2);

    const body = document.createElement("div");
    body.className = "roomMsgBody";

    const head = document.createElement("div");
    head.className = "roomMsgHead";
    const author = document.createElement("span");
    author.className = "roomMsgAuthor";
    author.textContent = mine ? "You" : handle(row.user_id);
    const time = document.createElement("span");
    time.className = "roomMsgTime";
    const when = new Date(Number(row.sent_at) / 1e6);
    time.textContent = isNaN(when.getTime())
      ? ""
      : when.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    head.append(author, time);
    body.append(head);

    if (row.attachment) {
      const img = document.createElement("img");
      img.className = "roomMsgImage";
      img.src = row.attachment;
      img.alt = mine ? "Your shared image" : `${handle(row.user_id)} shared an image`;
      img.loading = "lazy";
      img.title = "Click to enlarge";
      img.addEventListener("click", () => openLightbox(row.attachment, img.alt));
      body.append(img);
    }

    if (isSignal) {
      const tag = document.createElement("div");
      tag.className = "roomSignal";
      tag.textContent = "SIGNAL → TELEGRAM";
      body.append(tag);
    }

    if (content.trim()) {
      const text = document.createElement("div");
      text.className = "roomMsgText" + (isSignal ? " isSignal" : "");
      text.textContent = content;
      body.append(text);
    }

    article.append(avatar, body);
    $("roomMessages").append(article);
    if (opts.scroll !== false) scrollToEnd();
  }

  function setMessages(rows) {
    state.seen = new Set();
    $("roomMessages").replaceChildren();
    for (const row of rows || []) appendMessage(row, { scroll: false });
    scrollToEnd();
    paintEmpty();
  }

  function paintEmpty() {
    const empty = $("roomEmpty");
    const hasMessages = $("roomMessages").children.length > 0;
    empty.hidden = hasMessages;
    if (hasMessages) return;
    const signedIn = Boolean(token());
    if (!signedIn) empty.textContent = "Sign in to use symbol chat.";
    else if (!state.symbol) empty.textContent = "Open a chart to load its symbol room.";
    else empty.textContent = `No messages in #${state.symbol} yet.`;
  }

  function paintAttachment() {
    const box = $("roomAttach");
    if (!box) return;
    const current = state.attachment;
    box.hidden = !current;
    if (current) {
      $("roomAttachPreview").src = current.data;
      $("roomAttachLabel").textContent = current.label || "Image";
    } else {
      $("roomAttachPreview").removeAttribute("src");
    }
  }

  function setAttachment(data, label) {
    state.attachment = data ? { data, label: label || "Image" } : null;
    paintAttachment();
    paint();
  }

  function paint() {
    const signedIn = Boolean(token());
    const symbol = state.symbol;
    $("roomSymbol").textContent = symbol || "—";

    const locked = signedIn && Boolean(symbol) && state.paid === false;
    $("roomLocked").hidden = !locked;
    $("roomBody").hidden = locked;
    const news = $("roomNews");
    if (news) news.hidden = locked || !signedIn || !symbol;
    if (locked) {
      $("roomMeta").textContent = "paid plans only";
      closeSocket();
      return;
    }

    const canSend = signedIn && Boolean(symbol) && state.joined;
    $("roomMeta").textContent = !symbol ? "" : state.joined ? "joined" : "not joined";
    $("roomInput").disabled = !canSend;
    $("roomSend").disabled = !canSend;
    $("roomShareChart").disabled = !canSend;
    $("roomPickImage").disabled = !canSend;
    $("roomJoin").hidden = !signedIn || !symbol || state.joined;
    $("roomJoin").disabled = !signedIn || !symbol || state.paid === false;
    $("roomLeave").hidden = !state.joined;

    let hint;
    if (!signedIn) hint = "Sign in to use symbol chat.";
    else if (!symbol) hint = "Open a chart to load its symbol room.";
    else if (state.joined) {
      hint = `You are in #${symbol}. Share a chart or a message. Text starting with "signal" is marked for the Telegram bridge.`;
    } else hint = `Join #${symbol} to send messages to this room.`;
    $("roomHint").textContent = hint;

    paintEmpty();
    if (!canSend) setLive(false);
  }

  /* ---- Images ------------------------------------------------------------ */

  /// Downscale a data URL to a shareable size. Small images pass through.
  function shrinkImage(dataUrl) {
    return new Promise((resolve) => {
      const img = new Image();
      img.onload = () => {
        const edge = Math.max(img.width, img.height);
        if (edge <= MAX_IMAGE_EDGE && dataUrl.length <= MAX_IMAGE_CHARS) {
          resolve(dataUrl);
          return;
        }
        const scale = Math.min(1, MAX_IMAGE_EDGE / edge);
        const canvas = document.createElement("canvas");
        canvas.width = Math.max(1, Math.round(img.width * scale));
        canvas.height = Math.max(1, Math.round(img.height * scale));
        const ctx = canvas.getContext("2d");
        ctx.fillStyle = "#0b0e13";
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
        let out = canvas.toDataURL("image/jpeg", 0.85);
        if (out.length > MAX_IMAGE_CHARS) out = canvas.toDataURL("image/jpeg", 0.65);
        resolve(out);
      };
      img.onerror = () => resolve(dataUrl);
      img.src = dataUrl;
    });
  }

  async function shareChart() {
    hideError();
    if (!window.HRZApp || typeof HRZApp.captureActiveChart !== "function") {
      showError("Share chart works on the chart page only.");
      return;
    }
    const raw = HRZApp.captureActiveChart();
    if (!raw) {
      showError("The chart is not ready to share yet.");
      return;
    }
    const data = await shrinkImage(raw);
    if (data.length > MAX_IMAGE_CHARS) {
      showError("The chart image is too large to share.");
      return;
    }
    setAttachment(data, "Chart image");
    $("roomInput").focus();
  }

  function pickImage() {
    const input = $("roomImageFile");
    if (input) {
      input.value = "";
      input.click();
    }
  }

  async function imagePicked(event) {
    const file = event.target.files && event.target.files[0];
    if (!file) return;
    hideError();
    if (!/^image\/(png|jpeg|webp|gif)$/.test(file.type)) {
      showError("Pick a PNG, JPEG, WebP or GIF image.");
      return;
    }
    const read = () =>
      new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ""));
        reader.onerror = () => reject(new Error("Could not read that image."));
        reader.readAsDataURL(file);
      });
    try {
      const data = await shrinkImage(await read());
      if (data.length > MAX_IMAGE_CHARS) {
        showError("That image is too large to share (max about 2 MB).");
        return;
      }
      setAttachment(data, file.name || "Image");
    } catch (error) {
      showError(error.message);
    }
  }

  /* ---- News and events --------------------------------------------------- */

  function eventTag(symbol) {
    const s = String(symbol || "").toUpperCase();
    if (s.includes("BTC")) return "btc";
    if (s.includes("ETH")) return "eth";
    if (s.includes("SOL")) return "sol";
    if (s.includes("XRP")) return "xrp";
    if (s.includes("XAU") || s.includes("GOLD")) return "gold";
    if (s.includes("EUR") || s.includes("USD") || s.includes("DXY")) return "dollar";
    return "";
  }

  function sourceName(source) {
    return String(source || "news").replace(/_/g, " ");
  }

  function timeAgo(ns) {
    const ms = Number(ns) / 1e6;
    if (!Number.isFinite(ms) || ms <= 0) return "";
    const diff = Date.now() - ms;
    if (diff < 60_000) return "just now";
    if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}m ago`;
    if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}h ago`;
    return new Date(ms).toLocaleDateString([], { month: "short", day: "numeric" });
  }

  function fmtCountdown(nsLeft) {
    if (nsLeft <= 0) return "now";
    const totalSec = Math.floor(nsLeft / 1e9);
    const d = Math.floor(totalSec / 86400);
    const h = Math.floor((totalSec % 86400) / 3600);
    const m = Math.floor((totalSec % 3600) / 60);
    const s = totalSec % 60;
    if (d > 0) return `${d}d ${h}h`;
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    if (m > 0) return `${m}m ${String(s).padStart(2, "0")}s`;
    return `${s}s`;
  }

  function loadReminders() {
    try {
      const raw = JSON.parse(localStorage.getItem(REMINDER_KEY) || "[]");
      return Array.isArray(raw) ? raw : [];
    } catch (_) {
      return [];
    }
  }

  function saveReminders(list) {
    try { localStorage.setItem(REMINDER_KEY, JSON.stringify(list)); } catch (_) {}
  }

  function reminderActive(kind, next) {
    return loadReminders().some((r) => r.kind === kind && Number(r.next_ns) === Number(next));
  }

  function toggleReminder(kind, next, name, description) {
    const list = loadReminders();
    const idx = list.findIndex((r) => r.kind === kind && Number(r.next_ns) === Number(next));
    if (idx !== -1) {
      list.splice(idx, 1);
      saveReminders(list);
    } else {
      list.push({
        kind,
        next_ns: Number(next),
        name: name || String(kind || "").toUpperCase(),
        description: description || "",
        fired: false,
      });
      saveReminders(list);
      if (window.Notification && Notification.permission === "default") {
        try { Notification.requestPermission(); } catch (_) {}
      }
    }
    renderEvents();
  }

  function fireReminder(item) {
    const minutes = Math.max(0, Math.round((Number(item.next_ns) - Date.now() * 1e6) / 60e9));
    const when = minutes <= 0 ? "now" : minutes === 1 ? "in 1 minute" : `in ${minutes} minutes`;
    const text = `Reminder: ${item.name} releases ${when}.`;
    const alert = $("roomReminderAlert");
    if (alert) {
      alert.textContent = text;
      alert.hidden = false;
      clearTimeout(fireReminder._t);
      fireReminder._t = setTimeout(() => { alert.hidden = true; }, 60_000);
    }
    if (window.Notification && Notification.permission === "granted") {
      try { new Notification("HRZ event reminder", { body: text }); } catch (_) {}
    }
  }

  function checkReminders() {
    const list = loadReminders();
    if (!list.length) return;
    const now = Date.now() * 1e6;
    let changed = false;
    const kept = [];
    for (const item of list) {
      const next = Number(item.next_ns);
      if (!Number.isFinite(next)) continue;
      // An event more than an hour past is over: drop its reminder.
      if (next < now - 3_600_000_000_000) {
        changed = true;
        continue;
      }
      if (next - now <= REMIND_BEFORE_NS && next - now > -10 * 60 * 1e9 && !item.fired) {
        item.fired = true;
        changed = true;
        fireReminder(item);
      }
      kept.push(item);
    }
    if (changed) saveReminders(kept);
  }

  function renderEvents() {
    const box = $("roomNewsEvents");
    if (!box) return;
    box.replaceChildren();
    const now = Date.now() * 1e6;
    const upcoming = state.events
      .filter((e) => typeof e.next_ns === "number" && e.next_ns > now - 30 * 60 * 1e9)
      .sort((a, b) => a.next_ns - b.next_ns)
      .slice(0, 3);

    for (const event of upcoming) {
      const row = document.createElement("div");
      row.className = "roomEvent";

      const main = document.createElement("div");
      main.className = "roomEventMain";
      const name = document.createElement("span");
      name.className = "roomEventName";
      name.textContent = event.name || String(event.kind || "").toUpperCase();
      const desc = document.createElement("span");
      desc.className = "roomEventDesc";
      desc.textContent = event.description || event.rule || "";
      desc.title = desc.textContent;
      main.append(name, desc);

      const side = document.createElement("div");
      side.className = "roomEventSide";
      const when = document.createElement("span");
      when.className = "roomEventTime";
      when.dataset.next = String(event.next_ns);
      when.textContent = `in ${fmtCountdown(event.next_ns - now)}`;
      when.title = new Date(event.next_ns / 1e6).toLocaleString();
      const remind = document.createElement("button");
      remind.type = "button";
      remind.className = "roomRemind";
      remind.dataset.kind = event.kind;
      remind.dataset.next = String(event.next_ns);
      const on = reminderActive(event.kind, event.next_ns);
      remind.classList.toggle("on", on);
      remind.textContent = on ? "Reminder on" : "Remind";
      remind.title = on
        ? "Reminder set for 15 minutes before this release"
        : "Remind me 15 minutes before this release";
      side.append(when, remind);

      row.append(main, side);
      box.append(row);
    }
    paintNewsEmpty();
  }

  function renderNews() {
    const box = $("roomNewsPosts");
    if (!box) return;
    box.replaceChildren();
    for (const item of state.news.slice(0, 4)) {
      const link = document.createElement("a");
      link.className = "roomNewsPost";
      if (item.url) {
        link.href = item.url;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
      } else {
        link.href = "/news";
        link.target = "_blank";
        link.rel = "noopener";
      }
      const meta = document.createElement("div");
      meta.className = "roomNewsPostMeta";
      const source = document.createElement("span");
      source.textContent = sourceName(item.source);
      const dot = document.createElement("span");
      dot.textContent = "·";
      const ago = document.createElement("span");
      ago.textContent = timeAgo(item.published_ns);
      meta.append(source, dot, ago);

      const title = document.createElement("div");
      title.className = "roomNewsPostTitle";
      title.textContent = item.title || "";

      link.append(meta, title);
      if (item.summary) {
        const summary = document.createElement("div");
        summary.className = "roomNewsPostSummary";
        summary.textContent = item.summary;
        link.append(summary);
      }
      box.append(link);
    }
    paintNewsEmpty();
  }

  function paintNewsEmpty() {
    const empty = $("roomNewsEmpty");
    if (!empty) return;
    const has =
      $("roomNewsPosts").children.length > 0 || $("roomNewsEvents").children.length > 0;
    empty.hidden = has;
    if (!has) {
      empty.textContent = state.newsLoaded ? "No news or events right now." : "Loading news…";
    }
  }

  function paintCountdowns() {
    const now = Date.now() * 1e6;
    for (const node of document.querySelectorAll("#roomNewsEvents .roomEventTime")) {
      const next = Number(node.dataset.next);
      if (!Number.isFinite(next)) continue;
      const left = next - now;
      node.textContent = left <= 0 ? "released" : `in ${fmtCountdown(left)}`;
    }
  }

  async function loadNewsAndEvents(force) {
    if (!$("roomNewsEvents")) return;
    const symbol = state.symbol;
    const needEvents = force || !state.events.length || Date.now() - state.eventsAt > 5 * 60_000;
    try {
      if (needEvents) {
        const sched = await call("/econ/next");
        if (symbol !== state.symbol) return;
        state.events = Array.isArray(sched && sched.releases) ? sched.releases : [];
        state.eventsAt = Date.now();
        renderEvents();
      }
      const tag = eventTag(symbol);
      let items = [];
      if (tag) {
        const tagged = await call(`/news/latest?tag=${encodeURIComponent(tag)}&limit=4`);
        items = tagged && Array.isArray(tagged.items) ? tagged.items : [];
      }
      if (!items.length) {
        const latest = await call("/news/latest?limit=4");
        items = latest && Array.isArray(latest.items) ? latest.items : [];
      }
      if (symbol !== state.symbol) return;
      state.news = items;
      state.newsLoaded = true;
      renderNews();
    } catch (_) {
      if (symbol !== state.symbol) return;
      state.newsLoaded = true;
      renderNews();
    }
    paintNewsEmpty();
    paintCountdowns();
  }

  /* ---- Socket ------------------------------------------------------------ */

  function closeSocket() {
    if (state.socket) {
      state.socket.onclose = null;
      state.socket.onopen = null;
      state.socket.onmessage = null;
      state.socket.onerror = null;
      state.socket.close();
      state.socket = null;
    }
    setLive(false);
  }

  function openSocket() {
    closeSocket();
    if (!token() || !state.symbol || state.paid === false) return;
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    const url =
      `${scheme}://${location.host}/ws/symbol-room/${encodeURIComponent(state.symbol)}` +
      `?token=${encodeURIComponent(token())}`;
    let socket;
    try { socket = new WebSocket(url); } catch (_) { return; }
    state.socket = socket;
    socket.onopen = () => { if (state.socket === socket) setLive(true); };
    socket.onclose = () => { if (state.socket === socket) setLive(false); };
    socket.onerror = () => { if (state.socket === socket) setLive(false); };
    socket.onmessage = (event) => {
      if (state.socket !== socket) return;
      let frame;
      try { frame = JSON.parse(event.data); } catch (_) { return; }
      if (frame.type === "subscribed") {
        const history = frame.detail && frame.detail.history;
        if (Array.isArray(history) && history.length) setMessages(history);
      } else if (frame.type === "data" && frame.payload) {
        appendMessage(frame.payload);
        paintEmpty();
      }
    };
  }

  /* ---- Session and load -------------------------------------------------- */

  function signedOut() {
    state.me = null;
    state.joined = false;
    state.paid = null;
    state.readyFor = "";
    clearMessages();
    closeSocket();
    setAttachment(null, "");
  }

  async function loadRoom() {
    const symbol = state.symbol;
    try {
      const [advocates, messages] = await Promise.all([
        call(`/symbol-rooms/${encodeURIComponent(symbol)}/advocates`),
        call(`/symbol-rooms/${encodeURIComponent(symbol)}/messages?limit=100`),
      ]);
      if (symbol !== state.symbol) return;
      state.joined = Boolean(
        state.me && Array.isArray(advocates) && advocates.some((row) => row.user_id === state.me.id)
      );
      setMessages(messages);
      openSocket();
    } catch (error) {
      if (symbol !== state.symbol) return;
      if (error.status === 402) { state.paid = false; return; }
      if (error.status === 401) { signedOut(); return; }
      showError(error.message);
    }
  }

  async function refresh(force) {
    if (!$("pane-room")) return;
    const symbol = activeSymbol();
    if (!force && symbol === state.symbol && state.readyFor === symbol) {
      paint();
      return;
    }
    if (symbol !== state.symbol || force) {
      state.symbol = symbol;
      state.joined = false;
      state.readyFor = "";
      state.news = [];
      state.newsLoaded = false;
      renderNews();
      clearMessages();
      closeSocket();
      setAttachment(null, "");
    }
    hideError();

    if (!token()) {
      signedOut();
      paint();
      return;
    }

    try {
      state.me = await call("/auth/me");
    } catch (error) {
      if (error.status === 401) {
        signedOut();
        paint();
        return;
      }
    }

    if (!symbol) {
      state.readyFor = "";
      paint();
      return;
    }

    // Entitlements first, so a Free account gets the upgrade card without a
    // failed room call. If billing is unreachable, the room route decides.
    let paid = true;
    try {
      const subscription = await call("/billing/subscription");
      paid = Boolean(subscription && subscription.features && subscription.features.symbol_rooms);
    } catch (error) {
      if (error.status === 401) {
        signedOut();
        paint();
        return;
      }
    }
    state.paid = paid;
    if (!paid) {
      state.readyFor = symbol;
      paint();
      return;
    }

    paint();
    await loadRoom();
    if (state.symbol === symbol) state.readyFor = symbol;
    paint();
    if (state.paid !== false) await loadNewsAndEvents(false);
  }

  /* ---- Actions ----------------------------------------------------------- */

  async function join() {
    if (!token() || !state.symbol) return;
    hideError();
    $("roomJoin").disabled = true;
    try {
      await call(`/symbol-rooms/${encodeURIComponent(state.symbol)}/join`, {
        method: "POST",
        body: JSON.stringify({ workspace_name: `${state.symbol} room`, first_message: "" }),
      });
      await loadRoom();
    } catch (error) {
      if (error.status === 402) { state.paid = false; }
      else if (error.status === 401) { signedOut(); }
      else showError(error.message);
    }
    paint();
  }

  async function leave() {
    if (!token() || !state.symbol) return;
    hideError();
    try {
      await call(`/symbol-rooms/${encodeURIComponent(state.symbol)}/leave`, {
        method: "POST",
        body: JSON.stringify({}),
      });
      await loadRoom();
    } catch (error) {
      showError(error.message);
    }
    paint();
  }

  async function send(event) {
    event.preventDefault();
    const input = $("roomInput");
    const content = input.value.trim();
    const attachment = state.attachment ? state.attachment.data : undefined;
    if ((!content && !attachment) || !state.symbol || !token()) return;
    hideError();
    input.disabled = true;
    $("roomSend").disabled = true;
    let ok = false;
    try {
      const body = { content };
      if (attachment) body.attachment = attachment;
      await call(`/symbol-rooms/${encodeURIComponent(state.symbol)}/broadcast`, {
        method: "POST",
        body: JSON.stringify(body),
      });
      input.value = "";
      input.style.height = "auto";
      setAttachment(null, "");
      ok = true;
      if (!state.socket || state.socket.readyState !== WebSocket.OPEN) {
        const rows = await call(
          `/symbol-rooms/${encodeURIComponent(state.symbol)}/messages?limit=100`
        );
        setMessages(rows);
      }
    } catch (error) {
      if (error.status === 402) state.paid = false;
      else if (error.status === 401) signedOut();
      else showError(error.message);
    }
    paint();
    if (ok && state.joined) input.focus();
  }

  /* ---- Wire -------------------------------------------------------------- */

  function init() {
    if (!$("pane-room")) return;
    $("roomJoin").addEventListener("click", join);
    $("roomLeave").addEventListener("click", leave);
    $("roomComposer").addEventListener("submit", send);
    $("roomShareChart").addEventListener("click", shareChart);
    $("roomPickImage").addEventListener("click", pickImage);
    $("roomImageFile").addEventListener("change", imagePicked);
    $("roomAttachRemove").addEventListener("click", () => setAttachment(null, ""));
    $("roomUpgrade").addEventListener("click", () => {
      if (window.Shell && Shell.go) Shell.go("account", { section: "plan" });
    });
    $("roomInput").addEventListener("input", (event) => {
      event.target.style.height = "auto";
      event.target.style.height = Math.min(100, event.target.scrollHeight) + "px";
    });
    $("roomInput").addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        $("roomComposer").requestSubmit();
      }
    });

    const toggle = $("roomNewsToggle");
    if (toggle) {
      toggle.addEventListener("click", () => {
        const body = $("roomNewsBody");
        const opening = body.hidden;
        body.hidden = !opening;
        toggle.setAttribute("aria-expanded", String(opening));
        toggle.textContent = opening ? "−" : "+";
        toggle.title = opening ? "Hide news and events" : "Show news and events";
      });
    }
    const eventsBox = $("roomNewsEvents");
    if (eventsBox) {
      eventsBox.addEventListener("click", (event) => {
        const button = event.target.closest(".roomRemind");
        if (!button) return;
        const kind = button.dataset.kind;
        const next = Number(button.dataset.next);
        const found = state.events.find(
          (e) => e.kind === kind && Number(e.next_ns) === next
        );
        toggleReminder(kind, next, found && found.name, found && found.description);
      });
    }

    // The room follows the active chart's symbol. Other pane updates (bars,
    // overlays) do not change the symbol and do not reload the room.
    document.addEventListener("hrz:pane", () => {
      if (!onRoomTab()) return;
      if (activeSymbol() !== state.symbol) refresh(false);
    });
    document.addEventListener("hrz:inspector", (event) => {
      const tab = event.detail && event.detail.tab;
      if (tab === "room") {
        refresh(false);
      } else {
        // Leaving the tab stops the socket and makes the next open re-check
        // the plan, so a subscription bought in the Account panel shows up.
        state.readyFor = "";
        closeSocket();
      }
    });
    document.addEventListener("hrz:auth", (event) => {
      const signedIn = Boolean(event.detail && event.detail.signedIn);
      state.readyFor = "";
      if (!signedIn) {
        signedOut();
        paint();
        return;
      }
      if (onRoomTab()) refresh(true);
    });

    paint();
    if (onRoomTab()) refresh(false);
    checkReminders();
    setInterval(paintCountdowns, 15_000);
    setInterval(checkReminders, 15_000);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
