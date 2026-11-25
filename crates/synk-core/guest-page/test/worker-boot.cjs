// Runs the real guest-worker.js inside a node worker thread: gives it the `self` and
// relative `fetch` a browser worker has. workerData: { origin, workerFile, tamperChunk }.
"use strict";
const { parentPort, workerData } = require("worker_threads");
const realFetch = globalThis.fetch;
globalThis.fetch = (u, o) => realFetch(typeof u === "string" && u.startsWith("/") ? workerData.origin + u : u, o);
let chunks = 0;
const scope = {
  onmessage: null,
  postMessage(m, transfer) {
    // Test hook: corrupt the sealed bytes of one chunk inside the worker, before the page
    // sees them, as a bit flip in memory or a bug would. The page then holds (and resends)
    // the bad bytes, so the receiver must reject the chunk by its own tag.
    if (workerData.tamperChunk !== undefined && m.sealed && "last" in m) {
      if (chunks++ === workerData.tamperChunk) new Uint8Array(m.sealed)[30] ^= 1;
    }
    parentPort.postMessage(m, transfer || []);
  },
};
globalThis.self = scope;
parentPort.on("message", (d) => scope.onmessage && scope.onmessage({ data: d }));
require(workerData.workerFile);
