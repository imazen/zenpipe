// =====================================================================
// Native WASM backend for Media Lab (Slice 2, zenpipe#113)
//
// Drives `../worker.js` (zeneditor WASM) through the Controller backend
// contract with optional SharedArrayBuffer atomic generation cancellation.
//
// Supported operations map directly onto real `zeneditor` filter & tone-map
// nodes so Media Lab can qualify both the deterministic MODEL backend and
// real WASM execution side-by-side without weakening existing model tests.
// =====================================================================

const WASM_OPS = {
  invert: {
    adjustments: { 'zenfilters.invert': { enabled: true } },
    display: null,
  },
  'swap-rb': {
    adjustments: { 'zenfilters.saturation': { amount: -1.0 } },
    display: null,
  },
  fade: {
    adjustments: { 'zenfilters.exposure': { stops: 0.75 }, 'zenfilters.contrast': { amount: 0.25 } },
    display: {
      method: 'agx_punchy',
      exposure_ev: 0.0,
      slope: [1.0, 1.0, 1.0],
      offset: [0.0, 0.0, 0.0],
      power: [1.35, 1.35, 1.35],
      saturation: 1.4,
      source_peak_nits: 1000.0,
      diffuse_white_nits: 203.0,
      target_peak_nits: 203.0,
      gamut: 'soft_clip',
      canvas_color_space: 'srgb',
    },
  },
};

export const WASM_KINDS = Object.freeze(Object.keys(WASM_OPS));

export class WasmBackend {
  constructor({ workerUrl = '../worker.js' } = {}) {
    this.identity = 'wasm';
    this.kinds = WASM_KINDS;
    this._workerUrl = workerUrl;
    this._worker = null;
    this._sab = null;
    this._sabCell = null;
    this._genCounter = 0;
    this._nextMsgId = 1;
    this._pending = new Map();
    this._live = new Map();
    this._emit = () => {};
    this._lastFixtureKey = null;
    this._ready = null;
  }

  attach(emit) {
    this._emit = emit;
  }

  supports(kind) {
    return this.kinds.includes(kind);
  }

  hasSabCancel() {
    return this._sabCell !== null;
  }

  _ensureWorker() {
    if (this._ready) return this._ready;
    this._worker = new Worker(this._workerUrl);
    this._worker.addEventListener('message', e => {
      const msg = e.data;
      const p = this._pending.get(msg.id);
      if (!p) return;
      this._pending.delete(msg.id);
      if (msg.type === 'error') p.reject(new Error(msg.message));
      else p.resolve(msg);
    });
    this._worker.addEventListener('error', e => {
      for (const p of this._pending.values()) p.reject(new Error(e.message || 'worker error'));
      this._pending.clear();
    });
    this._ready = (async () => {
      if (typeof SharedArrayBuffer !== 'undefined' && self.crossOriginIsolated) {
        try {
          this._sab = new SharedArrayBuffer(8);
          this._sabCell = new Int32Array(this._sab);
          Atomics.store(this._sabCell, 0, 0);
          await this._send('init_sab', { sab: this._sab });
        } catch {
          this._sab = null;
          this._sabCell = null;
        }
      }
    })();
    return this._ready;
  }

  _send(type, data, transfer = []) {
    const id = this._nextMsgId++;
    return new Promise((resolve, reject) => {
      this._pending.set(id, { resolve, reject });
      this._worker.postMessage({ id, type, ...data }, transfer);
    });
  }

  _bumpGen() {
    if (this._sabCell) {
      this._genCounter = Atomics.add(this._sabCell, 0, 1) + 1;
      return this._genCounter;
    }
    return ++this._genCounter;
  }

  submit({ opId, generation, kind, payload }) {
    const spec = WASM_OPS[kind];
    if (!spec) {
      this._emit({ type: 'failed', opId, generation, backend: this.identity, reason: `unsupported:${kind}` });
      return;
    }
    const job = { generation, cancelled: false, gen: 0 };
    this._live.set(opId, job);
    this._emit({ type: 'started', opId, generation, backend: this.identity });

    (async () => {
      await this._ensureWorker();
      if (job.cancelled || !this._live.has(opId)) return;

      const frame = payload.frame;
      const key = `${generation}:${frame.width}x${frame.height}`;
      if (this._lastFixtureKey !== key) {
        const copy = new Uint8Array(frame.data.buffer.slice(frame.data.byteOffset, frame.data.byteOffset + frame.data.byteLength));
        await this._send('init_rgba', { width: frame.width, height: frame.height, data: copy.buffer }, [copy.buffer]);
        this._lastFixtureKey = key;
      }
      if (job.cancelled || !this._live.has(opId)) return;

      this._emit({ type: 'progress', opId, generation, backend: this.identity, detail: { step: 1, of: 2 } });
      const gen = this._bumpGen();
      job.gen = gen;

      const res = await this._send('overview', {
        adjustments: spec.adjustments,
        display: spec.display || {
          method: 'auto',
          exposure_ev: 0.0,
          slope: [1.0, 1.0, 1.0],
          offset: [0.0, 0.0, 0.0],
          power: [1.0, 1.0, 1.0],
          saturation: 1.0,
          source_peak_nits: 1000.0,
          diffuse_white_nits: 203.0,
          target_peak_nits: 203.0,
          gamut: 'soft_clip',
          canvas_color_space: 'srgb',
        },
        maxDim: Math.max(frame.width, frame.height),
        gen,
      });

      if (!this._live.has(opId)) return;
      this._live.delete(opId);

      if (job.cancelled || res.cancelled) {
        this._emit({ type: 'cancelled', opId, generation, backend: this.identity });
        return;
      }

      const data = new Uint8ClampedArray(res.pixels.buffer, res.pixels.byteOffset, res.pixels.byteLength);
      this._emit({
        type: 'completed',
        opId,
        generation,
        backend: this.identity,
        output: { width: res.width, height: res.height, data },
      });
    })().catch(err => {
      if (!this._live.has(opId)) return;
      this._live.delete(opId);
      if (job.cancelled || /cancel/i.test(err?.message || '')) {
        this._emit({ type: 'cancelled', opId, generation, backend: this.identity });
      } else {
        this._emit({
          type: 'failed',
          opId,
          generation,
          backend: this.identity,
          reason: err?.message || String(err),
        });
      }
    });
  }

  cancel(opId) {
    const job = this._live.get(opId);
    if (!job) return;
    job.cancelled = true;
    this._emit({ type: 'cancel-ack', opId, generation: job.generation, backend: this.identity });
    // Immediately trip the SharedArrayBuffer atomic generation cell so synchronous WASM stops.
    this._bumpGen();
    if (!this._sabCell && this._worker) {
      // Fallback when non-COI: terminate & respawn lazily.
      this._worker.terminate();
      this._worker = null;
      this._ready = null;
      this._lastFixtureKey = null;
      this._live.delete(opId);
      this._emit({ type: 'cancelled', opId, generation: job.generation, backend: this.identity });
    }
  }

  dispose() {
    if (this._worker) {
      this._worker.terminate();
      this._worker = null;
      this._ready = null;
      this._lastFixtureKey = null;
    }
    for (const [opId, job] of this._live) {
      this._emit({ type: 'cancelled', opId, generation: job.generation, backend: this.identity });
    }
    this._live.clear();
  }
}
