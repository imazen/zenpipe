// =====================================================================
// Worker Communication + SharedArrayBuffer atomic cancellation
// =====================================================================

let worker = null;
let nextMsgId = 0;
const pending = new Map(); // id -> { resolve, reject }

let cancelSab = null;
let cancelCell = null;
let currentCancelGen = 0;

export function hasSabCancel() {
  return cancelCell !== null;
}

/**
 * Increment the shared generation counter so any in-flight WASM render on the
 * primary worker observes cancellation via `enough::Stop` within < 20 ms.
 */
export function bumpCancelGen() {
  if (cancelCell) {
    currentCancelGen = Atomics.add(cancelCell, 0, 1) + 1;
    return currentCancelGen;
  }
  return ++currentCancelGen;
}

export function getCancelGen() {
  return currentCancelGen;
}

export function initWorker() {
  worker = new Worker('worker.js');
  worker.addEventListener('message', e => {
    const msg = e.data;
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    if (msg.type === 'error') p.reject(new Error(msg.message));
    else p.resolve(msg);
  });
  if (typeof SharedArrayBuffer !== 'undefined' && self.crossOriginIsolated) {
    try {
      cancelSab = new SharedArrayBuffer(8);
      cancelCell = new Int32Array(cancelSab);
      Atomics.store(cancelCell, 0, 0);
      sendToWorker('init_sab', { sab: cancelSab }).catch(() => {});
    } catch {
      cancelSab = null;
      cancelCell = null;
    }
  }
}

export function sendToWorker(type, data) {
  const id = nextMsgId++;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    const msg = { id, type, ...data };
    // Transfer ArrayBuffer if present (never transfer SharedArrayBuffer)
    const transfer = [];
    if (data?.data instanceof ArrayBuffer) transfer.push(data.data);
    if (data?.data instanceof Uint8Array && !(data.data.buffer instanceof SharedArrayBuffer)) {
      transfer.push(data.data.buffer);
    }
    worker.postMessage(msg, transfer);
  });
}
