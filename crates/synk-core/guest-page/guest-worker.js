/* Guest page worker (SPEC §4 "Guest receive", PROTOCOL §13.4).
   All crypto of the page runs here, in the WebAssembly module `guest.wasm` (BLAKE3 and
   XChaCha20-Poly1305 from reviewed Rust crates). The worker reads each file in slices
   of the chunk size the receiver chose (`chunkLog2` of `open`, 64 KiB to 16 MiB), never the whole file, hashes every chunk into the whole-file BLAKE3 root and
   seals it with a fresh random nonce from crypto.getRandomValues. It also makes the keyed
   check of requests and verifies the keyed check of answers, so the link key and the
   derived keys never leave this worker.

   Messages in:  { id, op, ... }   ops: init, open, tag, verify, chunk, root, close
   Messages out: { id, ... } or { id, error }
   Chunks are produced strictly in order per file; the page keeps the sealed bytes of the
   chunk in flight and resends exactly those bytes on a retry (a chunk is never sealed
   twice). */
(function () {
  "use strict";

  var LEGACY_LOG2 = 18; // chunk size when the page does not say (PROTOCOL §13.5)
  var NONCE = 24;
  var enc = new TextEncoder();
  var ex = null;      // wasm exports
  var batch = null;   // { id, keys: { auth, manifest, session }, files: [...] }

  // ---- wasm helpers: copy in, call, copy out, free --------------------------------

  function mem() { return new Uint8Array(ex.memory.buffer); }

  function put(bytes) {
    var p = ex.guest_alloc(bytes.length);
    mem().set(bytes, p);
    return p;
  }

  function withBuffers(inputs, outLen, fn) {
    var ptrs = [], out = 0;
    try {
      inputs.forEach(function (b) { ptrs.push(put(b)); });
      out = ex.guest_alloc(outLen);
      var ret = fn(ptrs, out);
      return { ret: ret, out: mem().slice(out, out + outLen) };
    } finally {
      inputs.forEach(function (b, i) { if (ptrs[i]) ex.guest_free(ptrs[i], b.length); });
      if (out) ex.guest_free(out, outLen);
    }
  }

  function deriveKey(context, material) {
    var c = enc.encode(context);
    return withBuffers([c, material], 32, function (p, out) {
      if (ex.guest_derive_key(p[0], c.length, p[1], material.length, out) !== 0) throw new Error("derive");
    }).out;
  }

  function keyedHash(key, data) {
    return withBuffers([key, data], 32, function (p, out) { ex.guest_keyed_hash(p[0], p[1], data.length, out); }).out;
  }

  function hash(data) {
    return withBuffers([data], 32, function (p, out) { ex.guest_hash(p[0], data.length, out); }).out;
  }

  function seal(key, aad, plain) {
    var nonce = new Uint8Array(NONCE);
    crypto.getRandomValues(nonce);
    var res = withBuffers([key, aad, nonce, plain], plain.length + NONCE + 16, function (p, out) {
      return ex.guest_seal(p[0], p[1], aad.length, p[2], p[3], plain.length, out);
    });
    if (res.ret !== plain.length + NONCE + 16) throw new Error("seal");
    return res.out;
  }

  function concat(parts) {
    var n = 0;
    parts.forEach(function (p) { n += p.length; });
    var out = new Uint8Array(n), at = 0;
    parts.forEach(function (p) { out.set(p, at); at += p.length; });
    return out;
  }

  function u32(n) { var b = new Uint8Array(4); new DataView(b.buffer).setUint32(0, n >>> 0); return b; }
  function u64(n) {
    var b = new Uint8Array(8), v = new DataView(b.buffer);
    if (n === "max") { v.setUint32(0, 0xffffffff); v.setUint32(4, 0xffffffff); }
    else { v.setUint32(0, Math.floor(n / 4294967296)); v.setUint32(4, n >>> 0); }
    return b;
  }

  function b64url(bytes) {
    var s = "";
    for (var i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
    return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function unb64url(text) {
    var b64 = String(text).replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4) b64 += "=";
    var bin = atob(b64), out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  // AAD of one sealed message (PROTOCOL §13.4): "synk/guest/v1" || batch_id || file u32 BE
  // || chunk u64 BE || last u8.
  function aad(file, index, last) {
    return concat([enc.encode("synk/guest/v1"), batch.id, u32(file), u64(index), new Uint8Array([last ? 1 : 0])]);
  }

  function chunkCount(size, chunk) { return Math.max(1, Math.ceil(size / chunk)); }

  function chunkSize(log2) {
    if (log2 === undefined || log2 === null) log2 = LEGACY_LOG2;
    if (!(log2 >= 16 && log2 <= 24) || Math.floor(log2) !== log2) throw new Error("chunk size");
    return Math.pow(2, log2);
  }

  // ---- operations -------------------------------------------------------------------

  async function opInit(m) {
    var resp = await fetch(m.wasmUrl, { cache: "no-store" });
    if (!resp.ok) throw new Error("wasm " + resp.status);
    var bytes = await resp.arrayBuffer();
    var inst = await WebAssembly.instantiate(bytes, {});
    ex = inst.instance.exports;
    return {};
  }

  function opOpen(m) {
    close();
    var chunk = chunkSize(m.chunkLog2);
    var material = concat([m.key, m.batchId]);
    batch = {
      id: m.batchId,
      chunk: chunk,
      keys: {
        session: deriveKey("synk guest v1 session", material),
        manifest: deriveKey("synk guest v1 manifest", material),
        auth: deriveKey("synk guest v1 auth", material)
      },
      files: m.files.map(function (f) {
        return { file: f, size: f.size, total: chunkCount(f.size, chunk), next: 0, hasher: ex.guest_hasher_new(), root: null };
      })
    };
    material.fill(0);
    var manifest = JSON.stringify({
      device: m.device || "",
      files: m.files.map(function (f) { return { name: f.name, size: f.size }; })
    });
    var sealed = seal(batch.keys.manifest, aad(0xffffffff, 0, true), enc.encode(manifest));
    return { sealed: sealed.buffer, transfer: [sealed.buffer] };
  }

  // tag = BLAKE3 keyed_hash(auth_key, method || path || counter u64 BE || BLAKE3(body))
  function opTag(m) {
    var body = m.body ? new Uint8Array(m.body) : new Uint8Array(0);
    var msg = concat([enc.encode(m.method), enc.encode(m.path), u64(m.counter), hash(body)]);
    return { tag: b64url(keyedHash(batch.keys.auth, msg)) };
  }

  // mac = BLAKE3 keyed_hash(auth_key, "resp" || request counter u64 BE || body)
  function opVerify(m) {
    var body = m.body ? new Uint8Array(m.body) : new Uint8Array(0);
    var want = keyedHash(batch.keys.auth, concat([enc.encode("resp"), u64(m.counter), body]));
    var got;
    try { got = unb64url(m.mac); } catch (e) { return { ok: false }; }
    if (got.length !== 32) return { ok: false };
    var diff = 0;
    for (var i = 0; i < 32; i++) diff |= got[i] ^ want[i];
    return { ok: diff === 0 };
  }

  async function opChunk(m) {
    var f = batch.files[m.file];
    if (!f) throw new Error("file");
    if (m.index !== f.next || f.next >= f.total) throw new Error("order");
    var start = m.index * batch.chunk;
    var end = Math.min(f.size, start + batch.chunk);
    var plain = new Uint8Array(await f.file.slice(start, end).arrayBuffer());
    if (plain.length !== end - start) throw new Error("changed"); // the file changed while sending
    var last = m.index === f.total - 1;
    // Seal first: if it fails nothing was hashed, so a retry cannot hash a chunk twice.
    var sealed = seal(batch.keys.session, aad(m.file, m.index, last), plain);
    updateHasher(f.hasher, plain);
    plain.fill(0);
    f.next++;
    return { sealed: sealed.buffer, last: last, transfer: [sealed.buffer] };
  }

  function updateHasher(h, bytes) {
    var p = put(bytes);
    try { ex.guest_hasher_update(h, p, bytes.length); } finally { ex.guest_free(p, bytes.length); }
  }

  // Seals the whole-file root once every chunk was produced (PROTOCOL §13.10: the plain
  // BLAKE3 hash of the whole file, sealed under the session key, chunk index u64::MAX).
  function opRoot(m) {
    var f = batch.files[m.file];
    if (!f || f.next !== f.total) throw new Error("order");
    if (!f.root) {
      f.root = withBuffers([], 32, function (p, out) { ex.guest_hasher_finalize(f.hasher, out); }).out;
    }
    var sealed = seal(batch.keys.session, aad(m.file, "max", true), f.root);
    return { sealed: sealed.buffer, root: f.root.slice().buffer, transfer: [sealed.buffer] };
  }

  function close() {
    if (batch && ex) {
      batch.files.forEach(function (f) { if (f.hasher) { ex.guest_hasher_free(f.hasher); f.hasher = 0; } });
      Object.keys(batch.keys).forEach(function (k) { batch.keys[k].fill(0); });
    }
    batch = null;
  }

  var OPS = { init: opInit, open: opOpen, tag: opTag, verify: opVerify, chunk: opChunk, root: opRoot, close: function () { close(); return {}; } };

  self.onmessage = function (e) {
    var m = e.data, op = OPS[m && m.op];
    Promise.resolve().then(function () {
      if (!op) throw new Error("op");
      if (m.op !== "init" && !ex) throw new Error("not ready");
      return op(m);
    }).then(function (res) {
      res.id = m.id;
      var t = res.transfer || [];
      delete res.transfer;
      self.postMessage(res, t);
    }, function (err) {
      self.postMessage({ id: m && m.id, error: String(err && err.message || err) });
    });
  };
})();
