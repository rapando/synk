/* Guest page for Synk guest receive (SPEC §4, PROTOCOL §13).
   This file is the page's user interface and state. It does not send anything itself:
   the encrypting send loop plugs in as `window.SynkGuest.transport` (tasks 3.4 and 3.5).
   Without it, Send reports that sending is not available in this version. */
(function () {
  "use strict";

  var $ = function (id) { return document.getElementById(id); };
  var SCREENS = ["loading", "choose", "waiting", "sending", "done", "problem", "ended"];

  var DEFAULT_LIMITS = { max_file_bytes: 2 * 1024 * 1024 * 1024, max_files: 100, max_link_bytes: 5 * 1024 * 1024 * 1024 };

  var app = {
    base: "",             // "/g/<token>/"
    key: null,            // Uint8Array(32), the link key from the fragment
    owner: "",
    limits: DEFAULT_LIMITS,
    windowEnd: 0,         // ms timestamp when new batches stop being accepted
    files: [],            // [{ file, name, size }] chosen, not yet sent
    send: null,           // the batch being sent: { items: [{name,size,done,state}], total, handle, paused }
    timer: 0
  };

  // ---- helpers -------------------------------------------------------------

  function formatBytes(n) {
    if (n < 1000) return n + " B";
    var units = ["KB", "MB", "GB", "TB"], v = n / 1000, i = 0;
    while (v >= 1000 && i < units.length - 1) { v /= 1000; i++; }
    return (v >= 100 ? v.toFixed(0) : v.toFixed(1)) + " " + units[i];
  }

  function formatClock(ms) {
    var s = Math.max(0, Math.floor(ms / 1000)), m = Math.floor(s / 60), r = s % 60;
    return m + ":" + (r < 10 ? "0" : "") + r;
  }

  // Unpadded base64url to bytes. Returns null for anything that is not exactly `length` bytes.
  function decodeKey(text, length) {
    if (typeof text !== "string" || !/^[A-Za-z0-9_-]+$/.test(text)) return null;
    var b64 = text.replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4) b64 += "=";
    var bin;
    try { bin = atob(b64); } catch (e) { return null; }
    if (bin.length !== length) return null;
    var out = new Uint8Array(length);
    for (var i = 0; i < length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  // Reads "#k=<key>" and removes the fragment from the address bar and history at once.
  function takeKey() {
    var m = /(?:^#|&)k=([^&]*)/.exec(location.hash || "");
    try { history.replaceState(null, "", location.pathname + location.search); } catch (e) { /* ignore */ }
    return m ? decodeKey(m[1], 32) : null;
  }

  function show(name) {
    SCREENS.forEach(function (s) { var el = $("screen-" + s); if (el) el.hidden = s !== name; });
  }

  function text(id, value) { var el = $(id); if (el) el.textContent = value; }
  function setHidden(id, hidden) { var el = $(id); if (el) el.hidden = hidden; }

  function windowLeft() { return app.windowEnd - Date.now(); }
  function windowOpen() { return windowLeft() > 0; }

  function ownerName() { return app.owner ? "@" + app.owner : "the Mac"; }

  function row(nameText, metaText, endNode) {
    var li = document.createElement("li");
    li.className = "row";
    var name = document.createElement("span");
    name.className = "name";
    name.textContent = nameText;
    var end = document.createElement("span");
    end.className = "end";
    var meta = document.createElement("span");
    meta.className = "meta";
    meta.textContent = metaText;
    end.appendChild(meta);
    if (endNode) end.appendChild(endNode);
    li.appendChild(name);
    li.appendChild(end);
    return li;
  }

  // ---- the ended screen ------------------------------------------------------

  // One identical screen for an expired, stopped, wrong or incomplete link.
  function showEnded() {
    stopTimer();
    text("ended-detail", app.send ? "Files already sending will finish." : "Ask for a new link.");
    show("ended");
  }

  // ---- choosing files ------------------------------------------------------

  function problem(msg) {
    var el = $("choose-problem");
    if (!el) return;
    el.textContent = msg || "";
    el.hidden = !msg;
  }

  function addFiles(list) {
    var rejected = "";
    for (var i = 0; i < list.length; i++) {
      var f = list[i];
      var dup = app.files.some(function (x) { return x.name === f.name && x.size === f.size && x.file.lastModified === f.lastModified; });
      if (dup) continue;
      if (f.size > app.limits.max_file_bytes) { rejected = f.name + " is larger than " + formatBytes(app.limits.max_file_bytes) + "."; continue; }
      if (app.files.length >= app.limits.max_files) { rejected = "You can send up to " + app.limits.max_files + " files at once."; break; }
      var total = app.files.reduce(function (n, x) { return n + x.size; }, 0) + f.size;
      if (total > app.limits.max_link_bytes) { rejected = "That is more than " + formatBytes(app.limits.max_link_bytes) + " for one link."; continue; }
      app.files.push({ file: f, name: f.name, size: f.size });
    }
    problem(rejected);
    renderChoose();
  }

  function removeFile(index) {
    app.files.splice(index, 1);
    problem("");
    renderChoose();
  }

  function renderChoose() {
    var list = $("file-list");
    list.textContent = "";
    app.files.forEach(function (item, i) {
      var rm = document.createElement("button");
      rm.type = "button";
      rm.className = "remove";
      rm.textContent = "×";
      rm.setAttribute("aria-label", "Remove " + item.name);
      rm.addEventListener("click", function () { removeFile(i); });
      list.appendChild(row(item.name, formatBytes(item.size), rm));
    });
    var total = app.files.reduce(function (n, x) { return n + x.size; }, 0);
    var n = app.files.length;
    var summary = $("choose-summary");
    summary.hidden = n === 0;
    summary.textContent = n + (n === 1 ? " file" : " files") + " · " + formatBytes(total);
    var send = $("send-btn");
    send.disabled = n === 0 || !windowOpen();
    send.textContent = n === 0 ? "Send" : "Send " + n + (n === 1 ? " file" : " files");
    $("choose-btn").textContent = n === 0 ? "Choose files" : "Add more files";
    $("choose-btn").disabled = !windowOpen();
  }

  // ---- the window timer ------------------------------------------------------

  function stopTimer() { if (app.timer) { clearInterval(app.timer); app.timer = 0; } }

  function tick() {
    var note = $("window-note");
    if (windowOpen()) {
      note.textContent = "You can add files for " + formatClock(windowLeft()) + ".";
      return;
    }
    note.textContent = "This link no longer accepts new files.";
    stopTimer();
    // Nothing is in flight: the link has ended for this guest.
    if (!app.send && !$("screen-choose").hidden) showEnded();
    if (!$("screen-done").hidden) { setHidden("more-btn", true); text("done-note", "This link no longer accepts new files."); }
    renderChoose();
  }

  function startTimer() {
    stopTimer();
    tick();
    app.timer = setInterval(tick, 1000);
  }

  // ---- sending (progress UI; the transport does the work) --------------------

  function transportApi() { return window.SynkGuest && window.SynkGuest.transport; }

  function fileStateText(item) {
    if (item.state === "Sending") {
      var pct = item.size ? Math.min(100, Math.floor(item.done * 100 / item.size)) : 100;
      return pct + "%";
    }
    return item.state;
  }

  // Bytes per second over the last ten seconds of progress; 0 until there is enough to say.
  function measureSpeed(s, now, bytes) {
    var w = s.samples;
    if (!w.length || w[w.length - 1].bytes !== bytes) w.push({ t: now, bytes: bytes });
    while (w.length > 1 && now - w[0].t > 10000) w.shift();
    var span = (now - w[0].t) / 1000;
    if (span < 1.5 || bytes <= w[0].bytes) return 0;
    return (bytes - w[0].bytes) / span;
  }

  function formatEta(seconds) {
    var s = Math.max(1, Math.round(seconds));
    if (s < 60) return "about " + s + " s left";
    if (s < 3600) return "about " + Math.round(s / 60) + " min left";
    return "about " + Math.floor(s / 3600) + " h " + Math.round((s % 3600) / 60) + " min left";
  }

  function stopSpeedTimer() { if (app.speedTimer) { clearInterval(app.speedTimer); app.speedTimer = 0; } }

  function renderSending() {
    var s = app.send;
    if (!s || $("screen-sending").hidden) { stopSpeedTimer(); return; }
    var list = $("send-list");
    list.textContent = "";
    var doneBytes = 0;
    s.items.forEach(function (item) {
      doneBytes += item.state === "Delivered" ? item.size : item.done;
      var tag = document.createElement("span");
      var cls = { Delivered: "emerald", Sending: "cyan", Paused: "amber", Failed: "rose", Expired: "rose" }[item.state];
      tag.className = "state" + (cls ? " " + cls : "");
      tag.textContent = fileStateText(item);
      list.appendChild(row(item.name, "", tag));
    });
    var pct = s.total ? Math.min(100, Math.floor(doneBytes * 100 / s.total)) : 0;
    var bar = $("send-bar");
    bar.setAttribute("aria-valuenow", String(pct));
    bar.firstElementChild.style.width = pct + "%";
    var speed = measureSpeed(s, Date.now(), doneBytes);
    var parts = [formatBytes(doneBytes) + " of " + formatBytes(s.total)];
    if (s.paused) parts.push("Paused");
    else if (speed > 0) { parts.push(formatBytes(Math.round(speed)) + "/s"); parts.push(formatEta((s.total - doneBytes) / speed)); }
    else if (doneBytes < s.total) parts.push("measuring speed");
    text("send-detail", parts.join(" · ") + "\nDirect · same Wi-Fi");
    $("pause-btn").textContent = s.paused ? "Resume" : "Pause";
  }

  // What the transport calls. Indexes follow the order of the chosen files.
  var ui = {
    waiting: function () { text("waiting-title", "Waiting for " + ownerName()); show("waiting"); },
    allowed: function () {
      text("sending-title", "Sending to " + ownerName());
      show("sending");
      renderSending();
      if (!app.speedTimer) app.speedTimer = setInterval(renderSending, 1000); // keeps speed and time left fresh between chunks
    },
    declined: function () {
      app.send = null;
      text("problem-title", "Not accepted");
      text("problem-detail", ownerName() + " did not accept these files. Nothing was sent.");
      $("problem-btn").textContent = "Back";
      $("problem-btn").onclick = function () { backToChoose(); };
      show("problem");
    },
    fileState: function (i, state) { if (app.send && app.send.items[i]) { app.send.items[i].state = state; renderSending(); } },
    progress: function (i, bytesDone) { if (app.send && app.send.items[i]) { var it = app.send.items[i]; it.state = "Sending"; it.done = Math.min(it.size, bytesDone); renderSending(); } },
    paused: function (isPaused) { if (app.send) { app.send.paused = isPaused; app.send.items.forEach(function (it) { if (it.state === "Sending" || it.state === "Paused") it.state = isPaused ? "Paused" : "Sending"; }); renderSending(); } },
    done: function () {
      var s = app.send, count = s ? s.items.length : 0, total = s ? s.total : 0;
      app.send = null;
      app.files = [];
      text("done-title", "Delivered to " + ownerName());
      text("done-detail", count + (count === 1 ? " file" : " files") + " · " + formatBytes(total));
      text("done-note", windowOpen() ? "You can add more files for " + formatClock(windowLeft()) + "." : "This link no longer accepts new files.");
      setHidden("more-btn", !windowOpen());
      show("done");
    },
    failed: function (message) {
      app.send = null;
      text("problem-title", "Sending stopped");
      text("problem-detail", message || "Something went wrong. Pick the files again to try again.");
      $("problem-btn").textContent = "Try again";
      $("problem-btn").onclick = function () { backToChoose(); };
      show("problem");
    },
    expired: function () { showEnded(); },
    ended: function () { app.send = null; showEnded(); }
  };

  function backToChoose() {
    problem("");
    renderChoose();
    if (!windowOpen()) { showEnded(); return; }
    show("choose");
  }

  function startSend() {
    if (!app.files.length || !windowOpen()) return;
    var t = transportApi();
    var items = app.files.map(function (f) { return { name: f.name, size: f.size, done: 0, state: "Waiting" }; });
    var total = items.reduce(function (n, x) { return n + x.size; }, 0);
    if (!t || typeof t.sendBatch !== "function") {
      text("problem-title", "Sending is not available");
      text("problem-detail", "This version of the page cannot send yet.");
      $("problem-btn").textContent = "Back";
      $("problem-btn").onclick = function () { backToChoose(); };
      show("problem");
      return;
    }
    app.send = { items: items, total: total, handle: null, paused: false, samples: [] };
    ui.waiting();
    try {
      app.send.handle = t.sendBatch({ base: app.base, key: app.key, chunkLog2: app.chunkLog2, files: app.files.map(function (f) { return f.file; }) }, ui);
    } catch (e) {
      ui.failed("Sending could not start.");
    }
  }

  function togglePause() {
    var s = app.send;
    if (!s || !s.handle) return;
    if (s.paused) { if (s.handle.resume) s.handle.resume(); ui.paused(false); }
    else { if (s.handle.pause) s.handle.pause(); ui.paused(true); }
  }

  function cancelWaiting() {
    var s = app.send;
    if (s && s.handle && s.handle.cancel) { try { s.handle.cancel(); } catch (e) { /* ignore */ } }
    app.send = null;
    backToChoose();
  }

  // ---- starting up -------------------------------------------------------------

  function load() {
    show("loading");
    var ctl = typeof AbortController === "function" ? new AbortController() : null;
    var timeout = setTimeout(function () { if (ctl) ctl.abort(); }, 8000);
    fetch(app.base + "info", { cache: "no-store", signal: ctl ? ctl.signal : undefined })
      .then(function (r) {
        clearTimeout(timeout);
        if (r.status === 410 || r.status === 404) { showEnded(); return null; }
        if (!r.ok) throw new Error("status " + r.status);
        return r.json();
      })
      .then(function (info) {
        if (!info) return;
        // The receiver's chunk size; a page that finds none assumes 256 KiB (v1).
        var cl = Number(info.chunk_log2);
        app.chunkLog2 = Number.isInteger(cl) && cl >= 16 && cl <= 24 ? cl : 18;
        app.owner = typeof info.owner === "string" ? info.owner : "";
        var lim = info.limits || {};
        app.limits = {
          max_file_bytes: Number(lim.max_file_bytes) > 0 ? Number(lim.max_file_bytes) : DEFAULT_LIMITS.max_file_bytes,
          max_files: Number(lim.max_files) > 0 ? Number(lim.max_files) : DEFAULT_LIMITS.max_files,
          max_link_bytes: Number(lim.max_link_bytes) > 0 ? Number(lim.max_link_bytes) : DEFAULT_LIMITS.max_link_bytes
        };
        app.windowEnd = Date.now() + Math.max(0, Number(info.window_left_s) || 0) * 1000;
        document.title = "Send files to " + ownerName();
        text("choose-title", "Send files to " + ownerName());
        text("choose-sub", "Works on the same Wi-Fi as " + ownerName() + "'s device. Files are encrypted on this device and go straight there.");
        if (!windowOpen()) { showEnded(); return; }
        renderChoose();
        show("choose");
        startTimer();
      })
      .catch(function () {
        clearTimeout(timeout);
        text("problem-title", "Can't reach the Mac");
        text("problem-detail", "Check that this device is on the same Wi-Fi as the Mac.");
        $("problem-btn").textContent = "Try again";
        $("problem-btn").onclick = load;
        show("problem");
      });
  }

  function init() {
    app.key = takeKey();
    var path = location.pathname.replace(/\/?$/, "/");
    app.base = path;
    if (!app.key || !/^\/g\/[A-Za-z0-9_-]+\/$/.test(path)) { showEnded(); return; }

    var input = $("file-input");
    $("choose-btn").addEventListener("click", function () { input.click(); });
    input.addEventListener("change", function () { addFiles(input.files); input.value = ""; });
    $("send-btn").addEventListener("click", startSend);
    $("pause-btn").addEventListener("click", togglePause);
    $("waiting-cancel").addEventListener("click", cancelWaiting);
    $("more-btn").addEventListener("click", backToChoose);
    load();
  }

  window.SynkGuest = window.SynkGuest || {};
  window.SynkGuest.ui = ui;
  window.SynkGuest.util = { formatBytes: formatBytes, formatClock: formatClock, decodeKey: decodeKey };
  init();
})();
