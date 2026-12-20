// =====================================================================
// Display & zentone AgX Tone Map Panel + Canonical JSON Export
// =====================================================================

import { $, state, buildExportPolicyPayload } from './state.js';
import { sendToWorker } from './worker-client.js';
import { scheduleRender } from './render.js';
import { showInfo, showError } from './toasts.js';

const AGX_PRESETS = [
  { id: 'auto', label: 'Auto', method: 'auto', ev: 0, power: 1.0, sat: 1.0, warmth: 0 },
  { id: 'agx_default', label: 'AgX', method: 'agx_default', ev: 0, power: 1.0, sat: 1.0, warmth: 0 },
  { id: 'agx_punchy', label: 'Punchy', method: 'agx_punchy', ev: 0, power: 1.35, sat: 1.4, warmth: 0 },
  { id: 'agx_golden', label: 'Golden', method: 'agx_golden', ev: 0, power: 1.2, sat: 0.9, warmth: 0.12 },
  { id: 'agx_custom', label: 'Custom CDL', method: 'agx_custom', ev: 0.2, power: 1.25, sat: 1.15, warmth: 0.06 },
];

let curveTimer = null;

export function refreshSourceBadges() {
  const row = $('source-meta-badges');
  if (!row) return;
  const m = state.sourceMeta;
  const badges = [];
  if (m.format) badges.push({ text: m.format.toUpperCase(), cls: '' });
  badges.push({ text: m.is_hdr ? 'HDR' : 'SDR', cls: m.is_hdr ? 'badge-hdr' : '' });
  if (m.has_gain_map) badges.push({ text: 'GAIN MAP', cls: 'badge-hdr' });
  if (m.has_icc) badges.push({ text: 'ICC', cls: '' });
  if (m.has_exif) badges.push({ text: 'EXIF', cls: '' });
  if (m.has_xmp) badges.push({ text: 'XMP', cls: '' });
  if (state.display.canvas_color_space === 'display_p3') {
    badges.push({ text: 'P3 CANVAS', cls: 'badge-p3' });
  }
  row.innerHTML = badges
    .map(b => `<span class="meta-pill ${b.cls}">${b.text}</span>`)
    .join('');
}

function drawCurve(points) {
  const canvas = $('agx-mini-curve');
  if (!canvas) return;
  const ctx = canvas.getContext('2d');
  const w = canvas.width;
  const h = canvas.height;
  ctx.fillStyle = '#111';
  ctx.fillRect(0, 0, w, h);

  // Grid lines
  ctx.strokeStyle = '#262626';
  ctx.lineWidth = 1;
  for (let i = 1; i < 4; i++) {
    const gx = (w * i) / 4;
    const gy = (h * i) / 4;
    ctx.beginPath();
    ctx.moveTo(gx, 0); ctx.lineTo(gx, h);
    ctx.moveTo(0, gy); ctx.lineTo(w, gy);
    ctx.stroke();
  }

  if (!Array.isArray(points) || points.length < 2) {
    // Diagonal identity fallback
    ctx.strokeStyle = '#666';
    ctx.beginPath();
    ctx.moveTo(4, h - 4);
    ctx.lineTo(w - 4, 4);
    ctx.stroke();
    return;
  }

  // Each entry is [t, y_achromatic, ..., r, g, b, ...] — plot luma + RGB
  const plotSeries = (idx, color, width) => {
    ctx.strokeStyle = color;
    ctx.lineWidth = width;
    ctx.beginPath();
    const n = points.length;
    for (let i = 0; i < n; i++) {
      const row = points[i];
      const x = 4 + (i / (n - 1)) * (w - 8);
      const val = Math.max(0, Math.min(1, Number(row[idx] ?? row[1] ?? 0)));
      const y = h - 4 - val * (h - 8);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  };

  plotSeries(2, 'rgba(239,68,68,0.65)', 1.2);
  plotSeries(5, 'rgba(74,222,128,0.65)', 1.2);
  plotSeries(8, 'rgba(96,165,250,0.65)', 1.2);
  plotSeries(1, '#f5f5f5', 1.8);
}

export function refreshDisplayCurve() {
  if (curveTimer) clearTimeout(curveTimer);
  curveTimer = setTimeout(async () => {
    curveTimer = null;
    if (!state.sourceImage) {
      drawCurve([]);
      return;
    }
    try {
      const res = await sendToWorker('display_curve', { display: state.display });
      drawCurve(res.curve || []);
    } catch {
      drawCurve([]);
    }
  }, 60);
}

function updateCustomRowsVisibility() {
  const customBox = $('agx-custom-sliders');
  if (!customBox) return;
  const show = state.display.method === 'agx_custom';
  customBox.style.display = show ? '' : 'none';
}

function syncDisplayControls() {
  const sel = $('display-method-select');
  if (sel) sel.value = state.display.method;
  const ev = $('agx-ev');
  if (ev) {
    ev.value = state.display.exposure_ev;
    $('agx-ev-val').textContent = `${state.display.exposure_ev >= 0 ? '+' : ''}${state.display.exposure_ev.toFixed(2)} EV`;
  }
  const pow = $('agx-power');
  if (pow) {
    pow.value = state.display.power[0];
    $('agx-power-val').textContent = state.display.power[0].toFixed(2);
  }
  const sat = $('agx-sat');
  if (sat) {
    sat.value = state.display.saturation;
    $('agx-sat-val').textContent = state.display.saturation.toFixed(2);
  }
  const warmth = state.display.slope[0] - 1.0;
  const warm = $('agx-warmth');
  if (warm) {
    warm.value = warmth;
    $('agx-warmth-val').textContent = `${warmth >= 0 ? '+' : ''}${warmth.toFixed(2)}`;
  }
  const peak = $('agx-peak');
  if (peak) {
    peak.value = state.display.source_peak_nits;
    $('agx-peak-val').textContent = `${Math.round(state.display.source_peak_nits)} nit`;
  }
  const p3 = $('display-p3-toggle');
  if (p3) p3.checked = state.display.canvas_color_space === 'display_p3';

  document.querySelectorAll('.agx-preset-chip').forEach(btn => {
    btn.classList.toggle('active', btn.dataset.preset === state.display.method);
  });
  updateCustomRowsVisibility();
  refreshSourceBadges();
}

function onDisplayChanged() {
  syncDisplayControls();
  refreshDisplayCurve();
  scheduleRender();
}

export function resetDisplayState() {
  state.display.method = 'auto';
  state.display.exposure_ev = 0.0;
  state.display.slope = [1.0, 1.0, 1.0];
  state.display.offset = [0.0, 0.0, 0.0];
  state.display.power = [1.0, 1.0, 1.0];
  state.display.saturation = 1.0;
  state.display.source_peak_nits = 1000.0;
  syncDisplayControls();
  refreshDisplayCurve();
}

export function initDisplayPanel() {
  const strip = $('display-strip');
  if (!strip) return;

  strip.querySelector('h3')?.addEventListener('click', () => {
    strip.classList.toggle('collapsed');
  });

  const chipWrap = $('agx-preset-chips');
  if (chipWrap) {
    chipWrap.innerHTML = '';
    for (const p of AGX_PRESETS) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'preset-chip agx-preset-chip' + (p.id === state.display.method ? ' active' : '');
      btn.dataset.preset = p.id;
      btn.textContent = p.label;
      btn.addEventListener('click', () => {
        state.display.method = p.method;
        state.display.exposure_ev = p.ev;
        state.display.power = [p.power, p.power, p.power];
        state.display.saturation = p.sat;
        state.display.slope = [1.0 + p.warmth, 1.0, Math.max(0.5, 1.0 - p.warmth)];
        onDisplayChanged();
      });
      chipWrap.appendChild(btn);
    }
  }

  $('display-method-select')?.addEventListener('change', e => {
    state.display.method = e.target.value;
    onDisplayChanged();
  });

  $('agx-ev')?.addEventListener('input', e => {
    state.display.method = 'agx_custom';
    state.display.exposure_ev = parseFloat(e.target.value);
    onDisplayChanged();
  });
  $('agx-power')?.addEventListener('input', e => {
    state.display.method = 'agx_custom';
    const v = parseFloat(e.target.value);
    state.display.power = [v, v, v];
    onDisplayChanged();
  });
  $('agx-sat')?.addEventListener('input', e => {
    state.display.method = 'agx_custom';
    state.display.saturation = parseFloat(e.target.value);
    onDisplayChanged();
  });
  $('agx-warmth')?.addEventListener('input', e => {
    state.display.method = 'agx_custom';
    const w = parseFloat(e.target.value);
    state.display.slope = [1.0 + w, 1.0, Math.max(0.5, 1.0 - w)];
    onDisplayChanged();
  });
  $('agx-peak')?.addEventListener('input', e => {
    state.display.source_peak_nits = parseFloat(e.target.value);
    onDisplayChanged();
  });

  $('display-p3-toggle')?.addEventListener('change', e => {
    state.display.canvas_color_space = e.target.checked ? 'display_p3' : 'srgb';
    onDisplayChanged();
  });

  $('copy-canonical-btn')?.addEventListener('click', async () => {
    if (!state.sourceImage) {
      showInfo('Load an image first to export Canonical JSON.');
      return;
    }
    try {
      const res = await sendToWorker('canonical_json', {
        geometry: state.geometry,
        display: state.display,
        policy: buildExportPolicyPayload(),
      });
      const json = res.json || '{}';
      window.__lastCanonicalJson = json;
      if (navigator.clipboard?.writeText) {
        try { await navigator.clipboard.writeText(json); } catch {}
      }
      showInfo(`Canonical JSON copied (${json.length} bytes)`);
    } catch (err) {
      showError(`Canonical JSON failed: ${err.message}`);
    }
  });

  syncDisplayControls();
  drawCurve([]);
}
