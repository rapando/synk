// End-to-end test of the guest page's transport and worker against the real Rust listener
// (crates/synk-core/examples/guest_harness.rs, loopback only). No browser: node's fetch,
// File and worker_threads stand in for the browser's. Run: `just test-guest-page`.
import { spawn, execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { Worker } from "node:worker_threads";
import { createInterface } from "node:readline";
import { mkdtempSync, readdirSync, readFileSync, existsSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createHash, randomBytes } from "node:crypto";
import assert from "node:assert/strict";

const here = dirname(fileURLToPath(import.meta.url));
const pageDir = resolve(here, "..");
const repo = resolve(pageDir, "../../..");
const require = createRequire(import.meta.url);
const CHUNK = 262144;

// ---- the Rust listener ------------------------------------------------------------------

function buildHarness() {
  const bin = process.env.GUEST_HARNESS || join(repo, "target/debug/examples/guest_harness");
  if (!process.env.GUEST_HARNESS) {
    execFileSync("cargo", ["build", "-q", "-p", "synk-core", "--example", "guest_harness", "--features", "guest-test-loopback"], { cwd: repo, stdio: "inherit" });
  }
  return bin;
}

async function startListener(bin, log2 = 18) {
  const dir = mkdtempSync(join(tmpdir(), "synk-guest-e2e-"));
  const child = spawn(bin, [dir, String(log2)], { stdio: ["pipe", "pipe", "inherit"] });
  const events = [];
  const waiters = [];
  createInterface({ input: child.stdout }).on("line", (line) => {
    let ev; try { ev = JSON.parse(line); } catch { return; }
    events.push(ev);
    for (const w of [...waiters]) if (w.pred(ev)) { waiters.splice(waiters.indexOf(w), 1); w.resolve(ev); }
  });
  const next = (pred, ms = 20000) => {
    const old = events.find(pred);
    if (old) return Promise.resolve(old);
    return new Promise((resolve, reject) => {
      const w = { pred, resolve };
      waiters.push(w);
      setTimeout(() => { const i = waiters.indexOf(w); if (i >= 0) { waiters.splice(i, 1); reject(new Error("timed out waiting for an event")); } }, ms);
    });
  };
  const ready = await next((e) => e.event === "ready");
  const url = new URL(ready.link);
  const key = decodeKey(new URLSearchParams(url.hash.slice(1)).get("k"));
  // The chunk size the page would read from `info`.
  const info = await (await fetch(url.origin + url.pathname.replace(/\/?$/, "/") + "info")).json();
  assert.equal(info.chunk_log2, log2, "info offers the chunk size the listener was started with");
  return {
    log2: info.chunk_log2, chunk: 1 << info.chunk_log2,
    dir, events, next, origin: url.origin, base: url.pathname.replace(/\/?$/, "/"), key,
    cmd: (c) => child.stdin.write(c + "\n"),
    files: () => readdirSync(dir).sort(),
    read: (n) => readFileSync(join(dir, n)),
    async close() { child.stdin.end(); await new Promise((r) => child.on("exit", r)); rmSync(dir, { recursive: true, force: true }); },
  };
}

function decodeKey(text) {
  return new Uint8Array(Buffer.from(text.replace(/-/g, "+").replace(/_/g, "/"), "base64"));
}

// ---- the page's side, in node -----------------------------------------------------------

globalThis.window = globalThis;
globalThis.SynkGuest = {};
const transport = require(join(pageDir, "guest-transport.js"));
const realFetch = globalThis.fetch;

// One scenario: fetch and worker are wired to `s.origin`; `s.hooks` adds faults.
function wire(s, { tamperChunk, timing } = {}) {
  s.puts = []; s.bodies = new Map(); s.requests = [];
  globalThis.fetch = async (u, o = {}) => {
    const path = u;
    const method = o.method || "GET";
    const n = s.requests.push({ method, path }) - 1;
    const isPut = method === "PUT";
    if (isPut) s.puts.push(path);
    if (isPut && o.body) {
      const copy = Buffer.from(o.body);
      const seen = s.bodies.get(path);
      if (seen) s.resends = (s.resends || 0) + (seen.equals(copy) ? 1 : 0), assert.ok(seen.equals(copy), "a retry must carry the same sealed bytes");
      else s.bodies.set(path, copy);
    }
    const hook = s.hooks && s.hooks({ method, path, n, putIndex: s.puts.length - 1, opts: o });
    if (hook === "drop-before") throw new TypeError("network lost");
    if (hook && hook.body) o = { ...o, body: hook.body };
    const resp = await realFetch(s.origin + u, o);
    if (hook === "drop-after") throw new TypeError("network lost after the server answered");
    if (hook && hook.answer) return hook.answer(resp);
    return resp;
  };
  Object.assign(transport.env.timing, { pollMs: 50, backoffStartMs: 20, backoffMaxMs: 80, requestTimeoutMs: 10000 }, timing || {});
  transport.env.createWorker = () => {
    const w = new Worker(join(here, "worker-boot.cjs"), { workerData: { origin: s.origin, workerFile: join(pageDir, "guest-worker.js"), tamperChunk } });
    const api = { postMessage: (m, t) => w.postMessage(m, t), terminate: () => w.terminate() };
    w.on("message", (d) => api.onmessage && api.onmessage({ data: d }));
    w.on("error", () => api.onerror && api.onerror());
    return api;
  };
}

function makeUi() {
  const log = [];
  const done = new Promise((resolve) => { globalThis.__settle = resolve; });
  const final = {};
  const stop = (name) => (...a) => { log.push([name, ...a]); final.name = name; final.args = a; ui.resolve(name); };
  const ui = {
    log, final,
    resolve: () => {},
    waiting: (...a) => log.push(["waiting", ...a]),
    allowed: (...a) => log.push(["allowed", ...a]),
    fileState: (...a) => log.push(["fileState", ...a]),
    progress: (...a) => log.push(["progress", ...a]),
    paused: (...a) => log.push(["paused", ...a]),
    done: stop("done"), failed: stop("failed"), declined: stop("declined"), expired: stop("expired"), ended: stop("ended"),
  };
  ui.finished = new Promise((resolve) => { ui.resolve = resolve; });
  return ui;
}

const pattern = (size, seed) => { const b = Buffer.alloc(size); let x = seed >>> 0 || 1; for (let i = 0; i < size; i++) { x = (Math.imul(x, 1664525) + 1013904223) >>> 0; b[i] = x >>> 24; } return b; };
const sha = (b) => createHash("sha256").update(b).digest("hex");
const mk = (name, buf) => new File([buf], name);
const timeout = (p, ms = 30000) => Promise.race([p, new Promise((_, r) => setTimeout(() => r(new Error("scenario timed out")), ms))]);
const called = (ui, name) => ui.log.filter((l) => l[0] === name);

async function allowWhenWaiting(s) {
  const w = await s.next((e) => e.event === "waiting");
  s.cmd("allow " + w.batch);
  await s.next((e) => e.event === "allowed");
  return w;
}

// ---- scenarios -------------------------------------------------------------------------

const scenarios = [];
const scenario = (name, fn, log2 = 18) => scenarios.push({ name, fn, log2 });

scenario("sizes 0 B, 1 B, 256 KiB, 256 KiB + 1, 5 MiB arrive byte-identical", async (s) => {
  wire(s);
  const sizes = [0, 1, CHUNK, CHUNK + 1, 5 * 1024 * 1024];
  const data = sizes.map((n, i) => pattern(n, i + 7));
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: data.map((b, i) => mk(`f${i}-${b.length}.bin`, b)) }, ui);
  const w = await allowWhenWaiting(s);
  assert.equal(w.files, 5);
  assert.equal(w.total, sizes.reduce((a, b) => a + b, 0));
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done", JSON.stringify(ui.log.slice(-4)));
  const names = s.files();
  assert.deepEqual(names, sizes.map((n, i) => `f${i}-${n}.bin`).sort());
  data.forEach((b, i) => assert.equal(sha(s.read(`f${i}-${b.length}.bin`)), sha(b), `file ${i}`));
  assert.deepEqual(called(ui, "fileState").map((l) => l[2]), Array(5).fill("Delivered"));
  const last = called(ui, "progress").filter((l) => l[1] === 4).pop();
  assert.equal(last[2], sizes[4]);
  assert.ok(called(ui, "waiting").length >= 1 && called(ui, "allowed").length === 1);
});

// Throughput on loopback, only when GUEST_BENCH=<MiB> is set. Prints MB/s; not an assertion.
const benchLog2 = Number(process.env.GUEST_BENCH_LOG2 || 18);
if (process.env.GUEST_BENCH) scenario(`throughput on loopback (chunk 2^${benchLog2})`, async (s) => {
  wire(s);
  const mib = Number(process.env.GUEST_BENCH);
  const data = pattern(mib * 1024 * 1024, 3);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("bench.bin", data)] }, ui);
  await allowWhenWaiting(s);
  const t0 = performance.now();
  await timeout(ui.finished, 600000);
  const secs = (performance.now() - t0) / 1000;
  assert.equal(ui.final.name, "done");
  console.log(`   bench: ${mib} MiB in ${secs.toFixed(2)} s = ${(data.length / 1e6 / secs).toFixed(1)} MB/s, ${(secs * 1000 / (data.length / s.chunk)).toFixed(1)} ms per chunk, ${s.requests.length} requests`);
}, benchLog2);

scenario("network drops mid-file: the same sealed bytes are resent and the file resumes", async (s) => {
  const dropped = new Set();
  s.hooks = ({ method, putIndex }) => {
    if (method !== "PUT") return;
    // PUT 3: the request never reaches the receiver. PUT 6: the receiver stores it and the
    // answer is lost (the retry meets 409 with `next`). PUTs 9-11: three drops in a row.
    if (putIndex === 3 && !dropped.has(3)) { dropped.add(3); return "drop-before"; }
    if (putIndex === 6 && !dropped.has(6)) { dropped.add(6); return "drop-after"; }
    if (putIndex >= 9 && putIndex <= 11 && !dropped.has(putIndex)) { dropped.add(putIndex); return "drop-before"; }
  };
  wire(s);
  const data = pattern(5 * 1024 * 1024, 99);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("big.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done", JSON.stringify(ui.log.slice(-4)));
  assert.equal(sha(s.read("big.bin")), sha(data));
  assert.ok(dropped.size >= 5, "faults were injected");
  assert.ok(s.resends >= 4, "retries resent the same bytes: " + s.resends);
  assert.ok(called(ui, "paused").some((l) => l[1] === true) && called(ui, "paused").some((l) => l[1] === false), "Paused while offline, then back");
  // Chunk 20 of 21 chunks total, plus the retries: no chunk was ever sealed twice.
  assert.equal(s.bodies.size, 20);
});

scenario("a decline shows Declined and nothing is saved", async (s) => {
  wire(s);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("no.txt", pattern(1000, 1))] }, ui);
  const w = await s.next((e) => e.event === "waiting");
  s.cmd("decline " + w.batch);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "declined");
  assert.deepEqual(s.files(), []);
  assert.equal(s.puts.length, 0, "no chunk was sent");
});

scenario("a chunk altered in transit fails the keyed check and is resent", async (s) => {
  let hit = false;
  s.hooks = ({ method, putIndex, opts }) => {
    if (method === "PUT" && putIndex === 2 && !hit) { hit = true; const b = Buffer.from(opts.body); b[40] ^= 0x40; return { body: b }; }
  };
  wire(s);
  const data = pattern(CHUNK * 4 + 5, 5);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("t.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.ok(hit);
  assert.equal(ui.final.name, "done");
  assert.equal(sha(s.read("t.bin")), sha(data));
});

scenario("a chunk sealed wrongly fails its tag three times and the file fails; the other file arrives", async (s) => {
  wire(s, { tamperChunk: 1 }); // the second chunk the worker produces: file 0, chunk 1
  const a = pattern(CHUNK * 3, 11), b = pattern(CHUNK + 9, 12);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("bad.bin", a), mk("good.bin", b)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "failed");
  assert.deepEqual(s.files(), ["good.bin"], "the failed file leaves no partial data");
  assert.equal(sha(s.read("good.bin")), sha(b));
  assert.deepEqual(called(ui, "fileState").map((l) => l.slice(1)), [[0, "Failed"], [1, "Delivered"]]);
});

scenario("a wrong key never reaches the receiver: the link ends for the guest", async (s) => {
  wire(s);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: randomBytes(32), files: [mk("x.txt", pattern(10, 1))] }, ui);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "ended");
  assert.ok(!s.events.some((e) => e.event === "waiting"), "no batch was created");
  assert.deepEqual(s.files(), []);
});

scenario("an answer with a wrong or missing mac is ignored", async (s) => {
  let flipped = 0, stripped = 0;
  s.hooks = ({ method, n }) => {
    if (method !== "GET") return;
    const mode = flipped < 2 ? "flip" : stripped < 2 ? "strip" : null;
    if (!mode) return;
    return { answer: (r) => {
      const h = new Headers(r.headers);
      if (mode === "flip") { flipped++; const m = h.get("x-synk-mac"); h.set("x-synk-mac", (m[0] === "A" ? "B" : "A") + m.slice(1)); }
      else { stripped++; h.delete("x-synk-mac"); }
      // An answer an attacker forged: allowed, but it must not be believed.
      return r.arrayBuffer().then((b) => new Response(b, { status: r.status, headers: h }));
    } };
  };
  wire(s);
  const data = pattern(CHUNK * 2, 3);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("m.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.ok(flipped === 2 && stripped === 2, `${flipped} ${stripped}`);
  assert.equal(ui.final.name, "done");
  assert.equal(sha(s.read("m.bin")), sha(data));
});

scenario("a forged 'allowed' answer (valid JSON, no mac) does not start the send", async (s) => {
  s.hooks = ({ method, path }) => {
    if (method === "GET" && path.includes("/batches/")) {
      return { answer: () => new Response(JSON.stringify({ state: "allowed", files: [] }), { status: 200, headers: { "content-type": "application/json" } }) };
    }
  };
  wire(s);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("f.bin", pattern(100, 2))] }, ui);
  await s.next((e) => e.event === "waiting");
  await new Promise((r) => setTimeout(r, 400));
  assert.equal(called(ui, "allowed").length, 0);
  assert.equal(s.puts.length, 0);
  s.hooks = null; // stop forging; the real answers then apply
  const w = s.events.find((e) => e.event === "waiting");
  s.cmd("decline " + w.batch);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "declined");
});

scenario("pause holds the chunks, polling keeps going, resume finishes", async (s) => {
  wire(s);
  const data = pattern(CHUNK * 40, 21);
  const ui = makeUi();
  let handle;
  const origProgress = ui.progress;
  ui.progress = (i, n) => { origProgress(i, n); if (n === CHUNK * 3 && !ui.pausedAt) { ui.pausedAt = s.puts.length; handle.pause(); } };
  handle = transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("p.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await new Promise((r) => setTimeout(r, 500));
  const at = s.puts.length;
  assert.ok(at <= ui.pausedAt + 1, "no new chunk while paused: " + at + " vs " + ui.pausedAt);
  const polls = s.requests.filter((r) => r.method === "GET").length;
  await new Promise((r) => setTimeout(r, 300));
  assert.ok(s.requests.filter((r) => r.method === "GET").length > polls, "still polling while paused");
  assert.equal(s.puts.length, at);
  handle.resume();
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done");
  assert.equal(sha(s.read("p.bin")), sha(data));
});

scenario("cancel while waiting deletes the batch on the receiver", async (s) => {
  wire(s);
  const ui = makeUi();
  const handle = transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("c.bin", pattern(10, 4))] }, ui);
  await s.next((e) => e.event === "waiting");
  handle.cancel();
  const gone = await s.next((e) => e.event === "gone");
  assert.match(gone.why, /Cancelled/);
  assert.deepEqual(s.files(), []);
});

scenario("the link stopped mid-send: partial data is removed, the page shows Paused, then Expired", async (s) => {
  // The listener is gone, so the page cannot tell this from a lost network: it keeps
  // retrying (Paused) until its own 30-minute rule; shortened here to 700 ms.
  wire(s, { timing: { offlineLimitMs: 700 } });
  const data = pattern(CHUNK * 60, 31);
  const ui = makeUi();
  const origProgress = ui.progress;
  ui.progress = (i, n) => { origProgress(i, n); if (n === CHUNK * 2 && !ui.stopped) { ui.stopped = true; s.cmd("stop"); } };
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("s.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "expired");
  assert.ok(called(ui, "paused").some((l) => l[1] === true));
  assert.deepEqual(s.files(), []);
});

// ---- chunk size 2^22 (4 MiB, the product default) --------------------------------------------
// The same cases as above on the negotiated default, with files spanning several chunks.

const C22 = 1 << 22;

scenario("4 MiB chunks: sizes 0 B, 1 B, 4 MiB, 4 MiB + 1, 2 chunks + 777 arrive byte-identical", async (s) => {
  wire(s);
  assert.equal(s.log2, 22);
  const sizes = [0, 1, C22, C22 + 1, 2 * C22 + 777];
  const data = sizes.map((n, i) => pattern(n, i + 17));
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: data.map((b, i) => mk(`g${i}-${b.length}.bin`, b)) }, ui);
  const w = await allowWhenWaiting(s);
  assert.equal(w.total, sizes.reduce((a, b) => a + b, 0));
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done", JSON.stringify(ui.log.slice(-4)));
  data.forEach((b, i) => assert.equal(sha(s.read(`g${i}-${b.length}.bin`)), sha(b), `file ${i}`));
  assert.deepEqual(called(ui, "fileState").map((l) => l[2]), Array(5).fill("Delivered"));
  // Chunks per file: 1 (empty), 1, 1, 2, 3.
  assert.equal(s.puts.length, 8);
  assert.equal(Math.max(...[...s.bodies.values()].map((b) => b.length)), 24 + C22 + 16, "a full chunk is the largest request");
}, 22);

scenario("4 MiB chunks: network drops mid-file, the same sealed bytes are resent and the file resumes", async (s) => {
  const dropped = new Set();
  s.hooks = ({ method, putIndex }) => {
    if (method !== "PUT") return;
    if (putIndex === 1 && !dropped.has(1)) { dropped.add(1); return "drop-before"; }
    if (putIndex === 2 && !dropped.has(2)) { dropped.add(2); return "drop-after"; } // stored, answer lost: 409 next
    if (putIndex === 4 && !dropped.has(4)) { dropped.add(4); return "drop-before"; }
  };
  wire(s);
  const data = pattern(3 * C22 + 5, 77); // 4 chunks
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("big22.bin", data)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done", JSON.stringify(ui.log.slice(-4)));
  assert.equal(sha(s.read("big22.bin")), sha(data));
  assert.equal(dropped.size, 3, "faults were injected");
  assert.ok(s.resends >= 2, "retries resent the same bytes: " + s.resends);
  assert.ok(called(ui, "paused").some((l) => l[1] === true) && called(ui, "paused").some((l) => l[1] === false));
  assert.equal(s.bodies.size, 4, "each of the 4 chunks was sealed once");
}, 22);

scenario("4 MiB chunks: a chunk altered in transit is resent; a chunk sealed wrongly fails its file only", async (s) => {
  let hit = false;
  s.hooks = ({ method, putIndex, opts }) => {
    if (method === "PUT" && putIndex === 1 && !hit) { hit = true; const b = Buffer.from(opts.body); b[40] ^= 0x40; return { body: b }; }
  };
  wire(s, { tamperChunk: 3 }); // worker chunk 3 = file 1, chunk 0 (file 0 has 3 chunks)
  const a = pattern(C22 * 2 + 5, 41), b = pattern(C22 + 9, 42), c = pattern(100, 43);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, chunkLog2: s.log2, files: [mk("a.bin", a), mk("bad.bin", b), mk("c.bin", c)] }, ui);
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.ok(hit);
  assert.equal(ui.final.name, "failed");
  assert.deepEqual(s.files(), ["a.bin", "c.bin"], "the failed file leaves no partial data");
  assert.equal(sha(s.read("a.bin")), sha(a));
  assert.equal(sha(s.read("c.bin")), sha(c));
  assert.deepEqual(called(ui, "fileState").map((l) => l.slice(1)).sort((x, y) => x[0] - y[0]), [[0, "Delivered"], [1, "Failed"], [2, "Delivered"]]);
}, 22);

scenario("a page that is not told a chunk size assumes 256 KiB (listener at 18)", async (s) => {
  wire(s);
  const data = pattern(CHUNK * 3 + 1, 55);
  const ui = makeUi();
  transport.sendBatch({ base: s.base, key: s.key, files: [mk("legacy.bin", data)] }, ui); // no chunkLog2
  await allowWhenWaiting(s);
  await timeout(ui.finished);
  assert.equal(ui.final.name, "done");
  assert.equal(sha(s.read("legacy.bin")), sha(data));
  assert.equal(s.puts.length, 4);
});

// ---- run ------------------------------------------------------------------------------------

const bin = buildHarness();
let failed = 0;
const only = process.argv[2];
for (const { name, fn, log2 } of scenarios) {
  if (only && !name.includes(only)) continue;
  const s = await startListener(bin, log2);
  s.origin = s.origin; // eslint
  try {
    await timeout(fn(s), 60000);
    console.log("ok   " + name);
  } catch (e) {
    failed++;
    console.log("FAIL " + name + "\n     " + (e && e.stack || e).toString().split("\n").slice(0, 6).join("\n     "));
  } finally {
    globalThis.fetch = realFetch;
    await s.close();
  }
}
console.log(`${scenarios.length - failed}/${scenarios.length} scenarios passed`);
process.exit(failed ? 1 : 0);
