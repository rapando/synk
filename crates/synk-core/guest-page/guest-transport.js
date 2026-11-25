/* Guest page transport: the encrypting send loop (SPEC §4 "Guest receive", PROTOCOL §13).
   Loaded by guest.html before guest.js. guest.js calls
     window.SynkGuest.transport.sendBatch({ base, key, files }, ui)
   and gets back { pause, resume, cancel }. Every byte of crypto happens in the worker
   (guest-worker.js, guest.wasm); this file only does the HTTP and the control flow:

   - POST batches with the sealed manifest, then poll the batch about once a second;
   - on allowed, send each file in order, one chunk in flight (the size the receiver chose in `info`, cfg.chunkLog2, 4 MiB by default), each request with
     the keyed check X-Synk-Auth and a counter that rises with every request;
   - answers carry X-Synk-Mac; an answer with a wrong or missing mac is ignored (retried);
   - after a network error the SAME sealed bytes are sent again, never a new seal; the
     server's acked count and a 409 `next` say where to continue;
   - after the last chunk send the sealed root (finish), then poll until each file is
     saved or failed and compare the root the receiver computed with our own.
   Words shown to the guest come only from the callbacks of guest.js. */
(function (root) {
  "use strict";

  var LEGACY_LOG2 = 18;  // chunk size when `info` did not say (PROTOCOL §13.5)
  var MAX_BAD_TAGS = 3; // the receiver fails a file on its third bad tag (§13.6)

  var env = {
    timing: {
      pollMs: 1000,            // batch status poll
      backoffStartMs: 1000,    // retry delay after a network error, doubling
      backoffMaxMs: 8000,
      offlineLimitMs: 30 * 60 * 1000, // the receiver expires the batch after 30 minutes
      requestTimeoutMs: 30000,
      authFailuresAtStart: 3   // wrong key: the link is not ours
    },
    createWorker: function (base) { return new Worker(base + "guest-worker.js"); },
    random: function (n) { var b = new Uint8Array(n); crypto.getRandomValues(b); return b; },
    now: function () { return Date.now(); },
    sleep: function (ms) { return new Promise(function (r) { setTimeout(r, ms); }); },
    deviceLabel: function () {
      var ua = (typeof navigator !== "undefined" && navigator.userAgent) || "";
      if (/iPhone/.test(ua)) return "iPhone";
      if (/iPad/.test(ua)) return "iPad";
      if (/Android/.test(ua)) return "Android phone or tablet";
      if (/Macintosh|Mac OS/.test(ua)) return "Mac";
      if (/Windows/.test(ua)) return "Windows PC";
      return "Browser";
    }
  };

  function b64url(bytes) {
    var s = "";
    for (var i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
    return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  // A failure worth retrying: network error, timeout, wrong mac, 403 auth, storage full.
  function Retry(why, auth) { this.why = why; this.auth = !!auth; }
  // The send is over: kind is "ended", "expired", "failed" or "cancelled".
  function Stop(kind, message) { this.kind = kind; this.message = message; }

  function WorkerRpc(worker) {
    var next = 1, pending = {};
    this.call = function (msg, transfer) {
      return new Promise(function (resolve, reject) {
        msg.id = next++;
        pending[msg.id] = { resolve: resolve, reject: reject };
        worker.postMessage(msg, transfer || []);
      });
    };
    function failAll(err) {
      var p = pending; pending = {};
      Object.keys(p).forEach(function (k) { p[k].reject(err); });
    }
    worker.onmessage = function (e) {
      var m = e.data, p = pending[m && m.id];
      if (!p) return;
      delete pending[m.id];
      if (m.error) p.reject(new Error(m.error)); else p.resolve(m);
    };
    worker.onerror = function () { failAll(new Error("worker")); };
    this.terminate = function () { failAll(new Error("closed")); try { worker.terminate(); } catch (e) { /* ignore */ } };
  }

  function sendBatch(cfg, ui) {
    var t = env.timing;
    var base = cfg.base;
    var files = cfg.files;
    var cancelled = false;
    var userPaused = false;
    var counter = 0;
    var chain = Promise.resolve();
    var inflight = null;
    var wake = null;      // wakes a sleep early (cancel, resume)
    var rpc = null;
    var worker = null;
    var chunkLog2 = cfg.chunkLog2 === undefined || cfg.chunkLog2 === null ? LEGACY_LOG2 : Number(cfg.chunkLog2);
    if (!(chunkLog2 >= 16 && chunkLog2 <= 24) || Math.floor(chunkLog2) !== chunkLog2) throw new Error("chunk size");
    var CHUNK = Math.pow(2, chunkLog2);
    var batchId = env.random(16);
    var batchPath = base + "batches/" + b64url(batchId);
    var sizes = files.map(function (f) { return f.size; });
    var outcome = sizes.map(function () { return "sending"; }); // sending | delivered | failed
    var ourRoot = [];     // per file: base64url of our whole-file BLAKE3 root
    var offline = false;

    function say(name, a, b) {
      if (cancelled) return;
      try { ui[name](a, b); } catch (e) { /* the page's problem, never ours */ }
    }

    function sleep(ms) {
      return new Promise(function (resolve) {
        var done = false;
        function fin() { if (!done) { done = true; wake = null; resolve(); } }
        wake = fin;
        env.sleep(ms).then(fin);
      });
    }

    function jitter(ms) { return ms + Math.floor(Math.random() * ms * 0.25); }

    function check() { if (cancelled) throw new Stop("cancelled"); }

    // ---- one request: the keyed check out, the mac of the answer in ------------------

    function exclusive(fn) {
      var run = chain.then(fn);
      chain = run.then(function () {}, function () {});
      return run;
    }

    // Resolves to { status, json, signed }. Throws Retry for a network error, a timeout or
    // an answer whose mac is wrong or missing (those are ignored).
    function request(method, path, body, headers, force) {
      return exclusive(async function () {
        if (!force) check();
        var c = ++counter;
        var bodyBytes = body || new Uint8Array(0);
        // The worker hashes the exact bytes that are sent. A chunk body is cloned to it once
        // (no extra slice copy when the array owns its whole buffer).
        var whole = bodyBytes.byteOffset === 0 && bodyBytes.byteLength === bodyBytes.buffer.byteLength;
        var tagRes = await rpc.call({ op: "tag", method: method, path: path, counter: c, body: whole ? bodyBytes.buffer : bodyBytes.slice().buffer });
        var h = { "X-Synk-Auth": c + "." + tagRes.tag };
        Object.keys(headers || {}).forEach(function (k) { h[k] = headers[k]; });
        var ctl = typeof AbortController === "function" ? new AbortController() : null;
        inflight = ctl;
        var timer = setTimeout(function () { if (ctl) ctl.abort(); }, t.requestTimeoutMs);
        var resp, bytes;
        try {
          resp = await fetch(path, { method: method, headers: h, body: body || undefined, cache: "no-store", credentials: "omit", signal: ctl ? ctl.signal : undefined });
          bytes = new Uint8Array(await resp.arrayBuffer());
        } catch (e) {
          throw new Retry("network");
        } finally {
          clearTimeout(timer);
          inflight = null;
        }
        if (!force) check();
        var json = null;
        if (bytes.length) { try { json = JSON.parse(new TextDecoder().decode(bytes)); } catch (e) { json = null; } }
        var mac = resp.headers.get("x-synk-mac");
        if (mac) {
          var v = await rpc.call({ op: "verify", counter: c, mac: mac, body: bytes.slice().buffer });
          if (!v.ok) throw new Retry("mac");
          return { status: resp.status, json: json, signed: true };
        }
        // Answers that never carry a mac: the keyed check failed (403 auth) or the link
        // ended (410). Anything else without one is not from the receiver: ignore it.
        if (resp.status === 403 || resp.status === 410) return { status: resp.status, json: json, signed: false };
        throw new Retry("mac");
      });
    }

    function errorKind(r) { return r.json && r.json.error; }

    // ---- retry with backoff, "Paused" while the network is out -------------------------

    async function retrying(fn, opts) {
      opts = opts || {};
      var delay = t.backoffStartMs, since = 0, authFails = 0;
      for (;;) {
        check();
        try {
          var v = await fn();
          if (offline) { offline = false; if (!userPaused) say("paused", false); }
          return v;
        } catch (e) {
          if (!(e instanceof Retry)) throw e;
          authFails = e.auth ? authFails + 1 : 0;
          // A wrong key can never pass: it is not our link.
          if (opts.authLimit && authFails >= opts.authLimit) throw new Stop("ended");
          if (!offline) { offline = true; since = env.now(); if (!userPaused) say("paused", true); }
          if (env.now() - since > t.offlineLimitMs) throw new Stop("expired");
          await sleep(jitter(delay));
          delay = Math.min(delay * 2, t.backoffMaxMs);
        }
      }
    }

    function retryAuth(r) {
      if (r.status === 403 && errorKind(r) === "auth") throw new Retry("auth", true);
    }

    // ---- batch status ----------------------------------------------------------------

    async function pollStatus() {
      return retrying(async function () {
        var r = await request("GET", batchPath, null);
        retryAuth(r);
        if (r.status === 410 || r.status === 404) return { state: "ended", files: [] };
        if (r.status === 200 && r.json && typeof r.json.state === "string") {
          return { state: r.json.state, files: Array.isArray(r.json.files) ? r.json.files : [] };
        }
        throw new Retry("status " + r.status);
      });
    }

    // While the guest has paused: keep asking, so the receiver sees the page alive and a
    // decline or end is noticed.
    async function gate() {
      while (userPaused) {
        check();
        var s = await pollStatus();
        if (s.state === "ended" || s.state === "declined") throw new Stop("ended");
        await sleep(t.pollMs);
      }
      check();
    }

    // ---- the steps -------------------------------------------------------------------

    async function start() {
      await rpc.call({ op: "init", wasmUrl: base + "guest.wasm" });
      var opened = await rpc.call({ op: "open", key: cfg.key, batchId: batchId, chunkLog2: chunkLog2, device: env.deviceLabel(), files: files });
      var sealed = new Uint8Array(opened.sealed);
      var body = new TextEncoder().encode(JSON.stringify({ batch_id: b64url(batchId), manifest: b64url(sealed) }));
      await retrying(async function () {
        var r = await request("POST", base + "batches", body, { "Content-Type": "application/json" });
        retryAuth(r);
        var kind = errorKind(r);
        if (r.status === 201) return;
        // The first answer was lost and the retry found the batch already there: ours.
        if (r.status === 409 && kind === "duplicate") return;
        if (r.status === 410) throw new Stop("ended");
        if (r.status === 429) throw new Retry("busy");
        if (r.status === 413) throw new Stop("failed", "These files are more than this link accepts.");
        if (r.status === 507) throw new Stop("failed", "There is not enough room to save these files.");
        throw new Stop("failed");
      }, { authLimit: t.authFailuresAtStart });
    }

    async function waitForAllow() {
      for (;;) {
        var s = await pollStatus();
        if (s.state === "allowed") return;
        if (s.state === "declined") throw new Stop("declined");
        if (s.state === "ended" || s.state === "unknown") throw new Stop("ended");
        await sleep(t.pollMs);
      }
    }

    // Sends the chunks of file i. Returns "sent", or "failed" when the receiver gave up on it.
    async function sendFile(i) {
      var size = sizes[i];
      var total = Math.max(1, Math.ceil(size / CHUNK));
      var n = 0, bad = 0, held = null; // held: the sealed bytes of the chunk in flight
      say("progress", i, 0);
      while (n < total) {
        await gate();
        var last = n === total - 1;
        if (!held || held.n !== n) {
          var c = await rpc.call({ op: "chunk", file: i, index: n });
          held = { n: n, sealed: new Uint8Array(c.sealed) };
        }
        var path = batchPath + "/files/" + i + "/chunks/" + n;
        var hdrs = { "Content-Type": "application/octet-stream" };
        if (last) hdrs["X-Synk-Last"] = "1";
        var res = await retrying(async function () {
          var r = await request("PUT", path, held.sealed, hdrs);
          retryAuth(r);
          var kind = errorKind(r);
          if (r.status === 204) return { ok: true };
          if (r.status === 409 && r.json && typeof r.json.next === "number") return { next: r.json.next };
          if (r.status === 400 && kind === "verification_failed") return { bad: true };
          if (r.status === 413 || r.status === 500) return { failed: true };
          if (r.status === 404 || r.status === 410) throw new Stop("ended");
          // forbidden (not allowed here), storage_full (receiver paused), anything else.
          throw new Retry("status " + r.status);
        });
        if (res.ok) {
          n++;
        } else if (res.next !== undefined) {
          // The receiver already has this chunk (its answer was lost), or is further on.
          if (res.next === n + 1) n++;
          else return "failed";
        } else if (res.bad) {
          // The chunk failed its tag on the way: the same sealed bytes go again, until the
          // receiver gives up on the file (third bad tag).
          if (++bad >= MAX_BAD_TAGS) return "failed";
          continue;
        } else {
          return "failed";
        }
        say("progress", i, Math.min(size, n * CHUNK));
      }
      return "sent";
    }

    async function finishFile(i) {
      var rt = await rpc.call({ op: "root", file: i });
      ourRoot[i] = b64url(new Uint8Array(rt.root));
      var sealed = new Uint8Array(rt.sealed);
      var bad = 0;
      for (;;) {
        await gate();
        var res = await retrying(async function () {
          var r = await request("POST", batchPath + "/files/" + i + "/finish", sealed, { "Content-Type": "application/octet-stream" });
          retryAuth(r);
          var kind = errorKind(r);
          if (r.status === 202) return { ok: true };
          if (r.status === 400 && kind === "verification_failed") return { bad: true };
          if (r.status === 404 || r.status === 410) throw new Stop("ended");
          if (r.status === 409 || r.status === 500) return { failed: true };
          throw new Retry("status " + r.status);
        });
        if (res.ok) return "verifying";
        if (res.bad && ++bad < MAX_BAD_TAGS) continue;
        return "failed";
      }
    }

    function markFailed(i) {
      outcome[i] = "failed";
      say("fileState", i, "Failed");
    }

    // After the last file: poll until every file is saved or failed. A file is Delivered
    // only when the receiver says saved and its root equals ours.
    async function settle() {
      for (;;) {
        var s = await pollStatus();
        if (s.state !== "allowed") throw new Stop("ended");
        var open = 0;
        for (var i = 0; i < sizes.length; i++) {
          if (outcome[i] !== "sending") continue;
          var f = s.files[i];
          if (!f) { open++; continue; }
          if (f.state === "saved") {
            if (typeof f.root === "string" && f.root === ourRoot[i]) { outcome[i] = "delivered"; say("fileState", i, "Delivered"); }
            else markFailed(i);
          } else if (f.state === "failed") {
            markFailed(i);
          } else {
            open++;
          }
        }
        if (!open) return;
        await sleep(t.pollMs);
      }
    }

    async function run() {
      worker = env.createWorker(base);
      rpc = new WorkerRpc(worker);
      await start();
      say("waiting");
      await waitForAllow();
      say("allowed");
      for (var i = 0; i < files.length; i++) {
        var sent = await sendFile(i);
        if (sent === "sent") sent = await finishFile(i);
        if (sent === "failed") markFailed(i);
        else say("progress", i, sizes[i]);
      }
      await settle();
      var allOk = outcome.every(function (o) { return o === "delivered"; });
      if (allOk) say("done"); else say("failed");
    }

    function cleanup() {
      if (rpc) { rpc.call({ op: "close" }).catch(function () {}).then(function () { rpc.terminate(); }); }
    }

    run().catch(function (e) {
      if (e instanceof Stop) {
        if (e.kind === "ended") say("ended");
        else if (e.kind === "declined") say("declined");
        else if (e.kind === "expired") say("expired");
        else if (e.kind === "failed") say("failed", e.message);
      } else {
        say("failed");
      }
    }).then(function () { if (!cancelled) cleanup(); }); // cancel() cleans up after its DELETE

    return {
      pause: function () { userPaused = true; },
      resume: function () { userPaused = false; if (wake) wake(); },
      cancel: function () {
        if (cancelled) return;
        // Tell the receiver once (best effort), then stop everything.
        cancelled = true;
        if (inflight) { try { inflight.abort(); } catch (e) { /* ignore */ } }
        if (wake) wake();
        var del = rpc ? request("DELETE", batchPath, null, null, true).catch(function () {}) : Promise.resolve();
        del.then(function () { cleanup(); });
      }
    };
  }

  root.SynkGuest = root.SynkGuest || {};
  root.SynkGuest.transport = { sendBatch: sendBatch, env: env };
  if (typeof module !== "undefined" && module.exports) module.exports = root.SynkGuest.transport;
})(typeof window !== "undefined" ? window : globalThis);
