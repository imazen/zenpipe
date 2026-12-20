// =====================================================================
// Built-in COEP/Offline-Safe Sample Gallery (incl. 16-bit BT.2020 PQ HDR)
// =====================================================================

// Pure-JS CRC32 + uncompressed zlib stored blocks so we can encode valid
// 16-bit HDR PQ PNGs (with `cICP` chunk) right in the browser with zero deps.
const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(bytes) {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function adler32(bytes) {
  let a = 1, b = 0;
  for (let i = 0; i < bytes.length; i++) {
    a = (a + bytes[i]) % 65521;
    b = (b + a) % 65521;
  }
  return ((b << 16) | a) >>> 0;
}

function zlibStore(raw) {
  const MAX_BLK = 65535;
  const blocks = Math.max(1, Math.ceil(raw.length / MAX_BLK));
  const out = new Uint8Array(2 + raw.length + blocks * 5 + 4);
  out[0] = 0x78;
  out[1] = 0x01;
  let pos = 2;
  for (let off = 0; off < raw.length || off === 0; off += MAX_BLK) {
    const len = Math.min(MAX_BLK, raw.length - off);
    const isLast = off + len >= raw.length ? 1 : 0;
    out[pos++] = isLast;
    out[pos++] = len & 0xff;
    out[pos++] = (len >>> 8) & 0xff;
    const nlen = (~len) & 0xffff;
    out[pos++] = nlen & 0xff;
    out[pos++] = (nlen >>> 8) & 0xff;
    out.set(raw.subarray(off, off + len), pos);
    pos += len;
    if (raw.length === 0) break;
  }
  const adl = adler32(raw);
  out[pos++] = (adl >>> 24) & 0xff;
  out[pos++] = (adl >>> 16) & 0xff;
  out[pos++] = (adl >>> 8) & 0xff;
  out[pos++] = adl & 0xff;
  return out;
}

function pngChunk(type, data) {
  const out = new Uint8Array(12 + data.length);
  const dv = new DataView(out.buffer);
  dv.setUint32(0, data.length, false);
  for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
  out.set(data, 8);
  dv.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)), false);
  return out;
}

function concatBytes(parts) {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

// ST 2084 PQ OETF: linear nits (0..10000) -> PQ [0..1]
function nitsToPq(nits) {
  const y = Math.max(0, Math.min(1, nits / 10000));
  const m1 = 0.1593017578125;
  const m2 = 78.84375;
  const c1 = 0.8359375;
  const c2 = 18.8515625;
  const c3 = 18.6875;
  const ym1 = Math.pow(y, m1);
  return Math.pow((c1 + c2 * ym1) / (1 + c3 * ym1), m2);
}

/**
 * Generate a real 16-bit BT.2020 PQ HDR PNG (`cICP = [9, 16, 0, 1]`) with a
 * 1,200-nit neon sunset core + saturated BT.2020 highlights for AgX HDR testing.
 */
function buildHdrSunsetPng(w = 640, h = 420) {
  const rowBytes = 1 + w * 6;
  const raw = new Uint8Array(rowBytes * h);
  for (let y = 0; y < h; y++) {
    const v = y / (h - 1);
    const rowOff = y * rowBytes;
    raw[rowOff] = 0;
    for (let x = 0; x < w; x++) {
      const u = x / (w - 1);
      // Sky gradient + blazing 1,200-nit sunset disc + reflective water + neon horizon
      const dx = (u - 0.5) * (w / h);
      const dy = v - 0.42;
      const dist = Math.hypot(dx, dy);
      const sun = Math.exp(-dist * dist * 28.0) * 1400.0;
      const halo = Math.exp(-dist * 3.8) * 380.0;
      const horizon = v < 0.62;
      let rNits, gNits, bNits;
      if (horizon) {
        const t = v / 0.62;
        rNits = 22 + 240 * Math.pow(t, 1.8) + sun * 1.15 + halo * 1.0;
        gNits = 12 + 95 * Math.pow(t, 2.4) + sun * 0.82 + halo * 0.42;
        bNits = 58 + 140 * Math.sin(u * Math.PI) * (1 - t * 0.5) + sun * 0.45 + halo * 0.25;
        // Mountain silhouette near horizon
        const ridge = 0.56 + 0.045 * Math.sin(u * 14.0) + 0.025 * Math.cos(u * 29.0);
        if (v > ridge) {
          rNits *= 0.14; gNits *= 0.12; bNits *= 0.18;
        }
      } else {
        // Shimmering water reflection
        const wt = (v - 0.62) / 0.38;
        const ripple = 0.75 + 0.25 * Math.sin(v * 140.0 + Math.sin(u * 20.0) * 3.0);
        const refl = Math.exp(-dx * dx * (18.0 - wt * 10.0)) * (680.0 * (1 - wt * 0.65)) * ripple;
        rNits = 18 + refl * 1.1 + 140 * (1 - wt) * 0.4;
        gNits = 14 + refl * 0.62 + 60 * (1 - wt) * 0.3;
        bNits = 36 + refl * 0.28 + 90 * Math.sin(u * Math.PI) * (1 - wt) * 0.5;
      }
      const p = rowOff + 1 + x * 6;
      const r16 = Math.round(nitsToPq(rNits) * 65535);
      const g16 = Math.round(nitsToPq(gNits) * 65535);
      const b16 = Math.round(nitsToPq(bNits) * 65535);
      raw[p] = (r16 >>> 8) & 0xff; raw[p + 1] = r16 & 0xff;
      raw[p + 2] = (g16 >>> 8) & 0xff; raw[p + 3] = g16 & 0xff;
      raw[p + 4] = (b16 >>> 8) & 0xff; raw[p + 5] = b16 & 0xff;
    }
  }
  const ihdr = new Uint8Array(13);
  const dv = new DataView(ihdr.buffer);
  dv.setUint32(0, w, false);
  dv.setUint32(4, h, false);
  ihdr[8] = 16; // 16-bit
  ihdr[9] = 2;  // RGB
  // cICP: primaries=9 (BT.2020), transfer=16 (SMPTE ST 2084 PQ), matrix=0 (RGB), full_range=1
  const cicp = new Uint8Array([9, 16, 0, 1]);
  return concatBytes([
    new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk('IHDR', ihdr),
    pngChunk('cICP', cicp),
    pngChunk('IDAT', zlibStore(raw)),
    pngChunk('IEND', new Uint8Array(0)),
  ]);
}

function canvasSampleToPng(w, h, drawFn) {
  const c = document.createElement('canvas');
  c.width = w;
  c.height = h;
  drawFn(c.getContext('2d'), w, h);
  return new Promise((resolve, reject) => {
    c.toBlob(async blob => {
      if (!blob) return reject(new Error('toBlob failed'));
      resolve({ buffer: await blob.arrayBuffer(), thumbUrl: c.toDataURL('image/jpeg', 0.82) });
    }, 'image/png');
  });
}

function drawAlpineLake(ctx, w, h) {
  const sky = ctx.createLinearGradient(0, 0, 0, h * 0.6);
  sky.addColorStop(0, '#0f2547');
  sky.addColorStop(0.55, '#3b73b5');
  sky.addColorStop(1, '#f4b572');
  ctx.fillStyle = sky;
  ctx.fillRect(0, 0, w, h * 0.62);

  // Sun glow
  const sun = ctx.createRadialGradient(w * 0.68, h * 0.28, 6, w * 0.68, h * 0.28, w * 0.28);
  sun.addColorStop(0, '#fffdf2');
  sun.addColorStop(0.25, 'rgba(255,220,145,0.85)');
  sun.addColorStop(1, 'rgba(255,170,90,0)');
  ctx.fillStyle = sun;
  ctx.fillRect(0, 0, w, h * 0.62);

  // Layered mountains
  const ridge = (yBase, amp, freq, phase, color) => {
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(0, h * 0.62);
    for (let x = 0; x <= w; x += 4) {
      const t = x / w;
      const y = yBase - Math.abs(Math.sin(t * freq + phase)) * amp - Math.sin(t * freq * 2.3) * amp * 0.3;
      ctx.lineTo(x, y);
    }
    ctx.lineTo(w, h * 0.62);
    ctx.closePath();
    ctx.fill();
  };
  ridge(h * 0.57, h * 0.22, 4.8, 0.4, '#455978');
  ridge(h * 0.60, h * 0.16, 7.2, 1.9, '#233146');
  ridge(h * 0.62, h * 0.08, 12.0, 0.9, '#122026');

  // Lake reflection
  const lake = ctx.createLinearGradient(0, h * 0.62, 0, h);
  lake.addColorStop(0, '#2a4159');
  lake.addColorStop(0.45, '#19354d');
  lake.addColorStop(1, '#0c1b29');
  ctx.fillStyle = lake;
  ctx.fillRect(0, h * 0.62, w, h * 0.38);
  for (let i = 0; i < 45; i++) {
    const y = h * 0.63 + (i / 45) * h * 0.35;
    const spread = 18 + i * 2.4;
    ctx.fillStyle = `rgba(255,215,155,${(0.38 * (1 - i / 50)).toFixed(3)})`;
    ctx.fillRect(w * 0.68 - spread * 0.5, y, spread, 2.2);
  }
}

function drawColorChart(ctx, w, h) {
  ctx.fillStyle = '#18181b';
  ctx.fillRect(0, 0, w, h);
  const colors = [
    '#735244', '#c29682', '#627a9d', '#576c43', '#8580b1', '#67bdaa',
    '#d67e2c', '#505ba6', '#c15a63', '#5e3c6c', '#9dbc40', '#e0a32e',
    '#383d96', '#469449', '#af363c', '#e7c71f', '#bb5695', '#0885a1',
    '#f3f3f2', '#c8c8c8', '#a0a0a0', '#7a7a79', '#555555', '#343434',
  ];
  const pad = Math.round(w * 0.05);
  const gap = Math.round(w * 0.02);
  const cw = (w - pad * 2 - gap * 5) / 6;
  const ch = (h * 0.72 - pad - gap * 3) / 4;
  for (let r = 0; r < 4; r++) {
    for (let c = 0; c < 6; c++) {
      ctx.fillStyle = colors[r * 6 + c];
      ctx.fillRect(pad + c * (cw + gap), pad + r * (ch + gap), cw, ch);
    }
  }
  // Saturated wide-gamut gradient bar at bottom
  const g = ctx.createLinearGradient(pad, 0, w - pad, 0);
  g.addColorStop(0, '#ff0040');
  g.addColorStop(0.25, '#ffaa00');
  g.addColorStop(0.5, '#00ee66');
  g.addColorStop(0.75, '#0099ff');
  g.addColorStop(1, '#dd00ff');
  ctx.fillStyle = g;
  ctx.fillRect(pad, h * 0.78, w - pad * 2, h * 0.14);
}

function drawSkewedDoc(ctx, w, h) {
  ctx.fillStyle = '#2d2a26';
  ctx.fillRect(0, 0, w, h);
  ctx.save();
  ctx.translate(w / 2, h / 2);
  ctx.rotate((-3.5 * Math.PI) / 180);
  const pw = w * 0.74, ph = h * 0.82;
  ctx.fillStyle = '#f5f2ea';
  ctx.fillRect(-pw / 2, -ph / 2, pw, ph);
  ctx.fillStyle = '#1f2937';
  ctx.font = `bold ${Math.round(w * 0.045)}px system-ui, sans-serif`;
  ctx.fillText('ZENPIPE STRAIGHTEN TEST', -pw * 0.42, -ph * 0.30);
  ctx.fillStyle = '#4b5563';
  for (let i = 0; i < 11; i++) {
    const y = -ph * 0.18 + i * ph * 0.068;
    ctx.fillRect(-pw * 0.42, y, pw * (0.84 - (i % 3) * 0.12), Math.max(3, h * 0.012));
  }
  ctx.strokeStyle = '#3b82f6';
  ctx.lineWidth = 3;
  ctx.strokeRect(-pw * 0.42, ph * 0.16, pw * 0.84, ph * 0.24);
  ctx.restore();
}

function makeHdrThumbDataUrl() {
  const c = document.createElement('canvas');
  c.width = 160; c.height = 105;
  const ctx = c.getContext('2d');
  const g = ctx.createLinearGradient(0, 0, 0, 105);
  g.addColorStop(0, '#1c1042');
  g.addColorStop(0.55, '#e84a27');
  g.addColorStop(0.62, '#160d1f');
  g.addColorStop(1, '#261436');
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, 160, 105);
  const s = ctx.createRadialGradient(80, 44, 3, 80, 44, 36);
  s.addColorStop(0, '#ffffff');
  s.addColorStop(0.3, '#ffdf78');
  s.addColorStop(1, 'rgba(255,90,40,0)');
  ctx.fillStyle = s;
  ctx.fillRect(0, 0, 160, 105);
  return c.toDataURL('image/jpeg', 0.85);
}

export const BUILTIN_SAMPLES = [
  {
    id: 'hdr-sunset',
    name: 'HDR 16-bit PQ Sunset',
    badge: 'HDR PQ',
    filename: 'hdr-neon-sunset-pq16.png',
    thumbUrl: () => makeHdrThumbDataUrl(),
    generate: async () => buildHdrSunsetPng(640, 420).buffer,
  },
  {
    id: 'alpine-lake',
    name: 'Alpine Lake',
    badge: 'SDR',
    filename: 'alpine-lake.png',
    thumbUrl: () => {
      const c = document.createElement('canvas'); c.width = 160; c.height = 105;
      drawAlpineLake(c.getContext('2d'), 160, 105);
      return c.toDataURL('image/jpeg', 0.82);
    },
    generate: async () => (await canvasSampleToPng(960, 640, drawAlpineLake)).buffer,
  },
  {
    id: 'color-chart',
    name: 'Color & Skin Chart',
    badge: 'P3 / Color',
    filename: 'color-chart.png',
    thumbUrl: () => {
      const c = document.createElement('canvas'); c.width = 160; c.height = 105;
      drawColorChart(c.getContext('2d'), 160, 105);
      return c.toDataURL('image/jpeg', 0.82);
    },
    generate: async () => (await canvasSampleToPng(900, 600, drawColorChart)).buffer,
  },
  {
    id: 'skewed-doc',
    name: 'Skewed Page (3.5°)',
    badge: 'Crop/Rot',
    filename: 'skewed-doc.png',
    thumbUrl: () => {
      const c = document.createElement('canvas'); c.width = 160; c.height = 105;
      drawSkewedDoc(c.getContext('2d'), 160, 105);
      return c.toDataURL('image/jpeg', 0.82);
    },
    generate: async () => (await canvasSampleToPng(840, 600, drawSkewedDoc)).buffer,
  },
];
