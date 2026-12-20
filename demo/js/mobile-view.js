// =====================================================================
// Touch-Native Mobile View (Apple Photos-style, SPEC.md §18-21)
// =====================================================================

import { $, state, getFilterAdjustments, buildExportPolicyPayload } from './state.js';
import { sendToWorker } from './worker-client.js';
import { scheduleRender } from './render.js';
import { syncDOMToState, formatVal } from './sidebar.js';
import { FILM_PRESETS, setActivePreset } from './presets.js';
import { refreshDisplayCurve, refreshSourceBadges } from './display-panel.js';
import { openExportModal } from './export-modal.js';
import { exportPool } from './worker-pool.js';
import { pushState } from './history.js';
import { showInfo, showError } from './toasts.js';

const CORE_ADJUST_KEYS = [
  { key: 'zenfilters.exposure.stops', label: 'Exposure', icon: '☀' },
  { key: 'zenfilters.brilliance.amount', label: 'Brilliance', icon: '✦' },
  { key: 'zenfilters.highlights_shadows.highlights', label: 'Highlights', icon: '◐' },
  { key: 'zenfilters.highlights_shadows.shadows', label: 'Shadows', icon: '◑' },
  { key: 'zenfilters.contrast.amount', label: 'Contrast', icon: '◔' },
  { key: 'zenfilters.black_point.amount', label: 'Black Pt', icon: '●' },
  { key: 'zenfilters.saturation.amount', label: 'Saturation', icon: '◉' },
  { key: 'zenfilters.vibrance.amount', label: 'Vibrance', icon: '◈' },
  { key: 'zenfilters.temperature.amount', label: 'Warmth', icon: '🔥' },
  { key: 'zenfilters.tint.amount', label: 'Tint', icon: '❖' },
  { key: 'zenfilters.clarity.amount', label: 'Clarity', icon: '▲' },
  { key: 'zenfilters.sharpen.amount', label: 'Sharpen', icon: '△' },
  { key: 'zenfilters.dehaze.amount', label: 'Dehaze', icon: '☁' },
  { key: 'zenfilters.vignette.amount', label: 'Vignette', icon: '◎' },
];

const MOBILE_AGX_OPS = [
  { id: 'auto', label: 'Auto' },
  { id: 'agx_default', label: 'AgX' },
  { id: 'agx_punchy', label: 'Punchy' },
  { id: 'agx_golden', label: 'Golden' },
  { id: 'agx_custom', label: 'Custom CDL' },
  { id: 'filmic_spline', label: 'Filmic' },
  { id: 'bt2408', label: 'BT.2408' },
  { id: 'bt2446a', label: 'BT.2446A' },
  { id: 'reinhard', label: 'Reinhard' },
  { id: 'mobius', label: 'Mobius' },
];

const ASPECT_PILLS = [
  { id: 'free', label: 'Free', ratio: null },
  { id: '1:1', label: '1:1', ratio: [1, 1] },
  { id: '4:3', label: '4:3', ratio: [4, 3] },
  { id: '3:2', label: '3:2', ratio: [3, 2] },
  { id: '16:9', label: '16:9', ratio: [16, 9] },
  { id: '9:16', label: '9:16', ratio: [9, 16] },
];

const MOBILE_FORMATS = [
  { id: 'jpeg', label: 'JPEG', ext: 'jpg', mime: 'image/jpeg' },
  { id: 'webp', label: 'WebP', ext: 'webp', mime: 'image/webp' },
  { id: 'avif', label: 'AVIF', ext: 'avif', mime: 'image/avif' },
  { id: 'jxl', label: 'JXL', ext: 'jxl', mime: 'image/jxl' },
  { id: 'png', label: 'PNG', ext: 'png', mime: 'image/png' },
];

let activeTab = 'adjust';
let selectedAdjustKey = CORE_ADJUST_KEYS[0].key;
let sheetDetent = 'half'; // 'collapsed' | 'half' | 'full'
let mobileExportFmt = 'jpeg';
let mobileExportQuality = 85;
let mobilePreviewTimer = null;
let lastStraightenDeg = 0;

function findParamMeta(adjustKey) {
  for (const node of state.sliderNodes) {
    for (const p of node.params) {
      if (p.adjustKey === adjustKey) return p;
    }
  }
  return null;
}

function vibrateTick() {
  if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
    try { navigator.vibrate(8); } catch {}
  }
}

/**
 * Create a 56px tall touch-native "scrub anywhere" ruler slider (SPEC.md §19.2).
 */
function buildTouchScrubber({ id, label, min, max, step, identity, unit, getValue, onInput, onCommit }) {
  const wrap = document.createElement('div');
  wrap.className = 'm-scrubber';
  wrap.dataset.scrubberId = id;
  wrap.innerHTML = `
    <div class="m-scrubber-head">
      <span class="m-scrubber-label">${label}</span>
      <span class="m-scrubber-val"></span>
      <button type="button" class="m-scrubber-reset" aria-label="Reset ${label}" title="Reset ${label}">&#x21BA;</button>
    </div>
    <div class="m-scrubber-track" role="slider" tabindex="0"
         aria-label="${label}" aria-valuemin="${min}" aria-valuemax="${max}">
      <div class="m-scrubber-ticks"></div>
      <div class="m-scrubber-fill"></div>
      <div class="m-scrubber-zero"></div>
      <div class="m-scrubber-thumb"></div>
    </div>
  `;

  const valEl = wrap.querySelector('.m-scrubber-val');
  const resetBtn = wrap.querySelector('.m-scrubber-reset');
  const track = wrap.querySelector('.m-scrubber-track');
  const fill = wrap.querySelector('.m-scrubber-fill');
  const zero = wrap.querySelector('.m-scrubber-zero');
  const thumb = wrap.querySelector('.m-scrubber-thumb');

  const span = Math.max(1e-6, max - min);
  const idPct = ((identity - min) / span) * 100;
  zero.style.left = `${idPct}%`;

  const renderVal = (v) => {
    const pct = Math.max(0, Math.min(100, ((v - min) / span) * 100));
    thumb.style.left = `${pct}%`;
    const left = Math.min(idPct, pct);
    const width = Math.abs(pct - idPct);
    fill.style.left = `${left}%`;
    fill.style.width = `${width}%`;
    valEl.textContent = formatVal(v, unit);
    track.setAttribute('aria-valuenow', String(v));
    const isId = Math.abs(v - identity) <= step * 0.5;
    resetBtn.style.opacity = isId ? '0.25' : '1';
  };

  let dragging = false;
  let startX = 0;
  let startVal = 0;
  let crossedIdentity = false;

  const setFromClientX = (clientX, relative) => {
    const rect = track.getBoundingClientRect();
    let raw;
    if (relative) {
      const dx = clientX - startX;
      raw = startVal + (dx / Math.max(120, rect.width)) * span;
    } else {
      const t = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
      raw = min + t * span;
    }
    let snapped = Math.round(raw / step) * step;
    snapped = Math.max(min, Math.min(max, Number(snapped.toFixed(4))));
    // Magnetic snap at identity
    if (Math.abs(snapped - identity) < span * 0.015) {
      snapped = identity;
      if (!crossedIdentity) {
        crossedIdentity = true;
        vibrateTick();
      }
    } else {
      crossedIdentity = false;
    }
    renderVal(snapped);
    onInput(snapped);
    return snapped;
  };

  track.addEventListener('pointerdown', e => {
    dragging = true;
    startX = e.clientX;
    startVal = getValue();
    crossedIdentity = Math.abs(startVal - identity) < 1e-4;
    track.setPointerCapture(e.pointerId);
    const v = setFromClientX(e.clientX, false);
    showFloatingReadout(`${label} ${formatVal(v, unit)}`);
  });
  track.addEventListener('pointermove', e => {
    if (!dragging) return;
    const v = setFromClientX(e.clientX, false);
    showFloatingReadout(`${label} ${formatVal(v, unit)}`);
  });
  const endDrag = () => {
    if (!dragging) return;
    dragging = false;
    hideFloatingReadout();
    onCommit?.(getValue());
  };
  track.addEventListener('pointerup', endDrag);
  track.addEventListener('pointercancel', endDrag);

  resetBtn.addEventListener('click', () => {
    renderVal(identity);
    onInput(identity);
    onCommit?.(identity);
    vibrateTick();
  });

  renderVal(getValue());
  wrap._sync = () => renderVal(getValue());
  return wrap;
}

let floatTimer = null;
function showFloatingReadout(text) {
  const el = $('mobile-float-readout');
  if (!el) return;
  el.textContent = text;
  el.classList.add('visible');
  if (floatTimer) clearTimeout(floatTimer);
}
function hideFloatingReadout() {
  const el = $('mobile-float-readout');
  if (!el) return;
  if (floatTimer) clearTimeout(floatTimer);
  floatTimer = setTimeout(() => el.classList.remove('visible'), 450);
}

// ─── Sheet detents ───

function applyDetent(detent) {
  sheetDetent = detent;
  const sheet = $('mobile-sheet');
  if (!sheet) return;
  sheet.classList.remove('detent-collapsed', 'detent-half', 'detent-full');
  sheet.classList.add(`detent-${detent}`);
}

function initSheetHandle() {
  const handle = $('mobile-sheet-handle');
  if (!handle) return;
  let startY = 0;
  let moved = false;
  handle.addEventListener('pointerdown', e => {
    startY = e.clientY;
    moved = false;
    handle.setPointerCapture(e.pointerId);
  });
  handle.addEventListener('pointermove', e => {
    if (Math.abs(e.clientY - startY) > 12) moved = true;
  });
  handle.addEventListener('pointerup', e => {
    const dy = e.clientY - startY;
    if (!moved) {
      applyDetent(sheetDetent === 'half' ? 'collapsed' : 'half');
    } else if (dy < -28) {
      applyDetent(sheetDetent === 'collapsed' ? 'half' : 'full');
    } else if (dy > 28) {
      applyDetent(sheetDetent === 'full' ? 'half' : 'collapsed');
    }
  });
}

// ─── Tab 1: Adjust (Apple Photos filmstrip + ruler scrubber) ───

function renderAdjustTab(container) {
  container.innerHTML = '';

  const strip = document.createElement('div');
  strip.className = 'm-filmstrip';
  for (const item of CORE_ADJUST_KEYS) {
    const meta = findParamMeta(item.key);
    if (!meta) continue;
    const val = state.adjustments[item.key] ?? meta.identity;
    const modified = Math.abs(val - meta.identity) > 1e-4;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'm-film-item' + (item.key === selectedAdjustKey ? ' active' : '') + (modified ? ' modified' : '');
    btn.dataset.adjustKey = item.key;
    btn.innerHTML = `<span class="m-film-icon">${item.icon}</span><span class="m-film-label">${item.label}</span><span class="m-film-dot"></span>`;
    btn.addEventListener('click', () => {
      selectedAdjustKey = item.key;
      renderAdjustTab(container);
    });
    strip.appendChild(btn);
  }
  container.appendChild(strip);

  const meta = findParamMeta(selectedAdjustKey) || findParamMeta(CORE_ADJUST_KEYS[0].key);
  if (meta) {
    const scrubber = buildTouchScrubber({
      id: meta.adjustKey,
      label: CORE_ADJUST_KEYS.find(c => c.key === meta.adjustKey)?.label || meta.label,
      min: meta.min,
      max: meta.max,
      step: meta.step || 0.05,
      identity: meta.identity,
      unit: meta.unit || '',
      getValue: () => state.adjustments[meta.adjustKey] ?? meta.identity,
      onInput: (v) => {
        state.adjustments[meta.adjustKey] = v;
        state.touchedSliders.add(meta.adjustKey);
        syncDOMToState();
        const filmBtn = strip.querySelector(`[data-adjust-key="${meta.adjustKey}"]`);
        if (filmBtn) filmBtn.classList.toggle('modified', Math.abs(v - meta.identity) > 1e-4);
        scheduleRender();
      },
      onCommit: () => pushState(),
    });
    container.appendChild(scrubber);
  }

  // Quick row: Auto Enhance + Reset All
  const actions = document.createElement('div');
  actions.className = 'm-action-row';
  actions.innerHTML = `
    <button type="button" class="m-pill-btn primary" id="m-auto-enhance-btn">&#x2728; Auto Enhance</button>
    <button type="button" class="m-pill-btn" id="m-all-filters-btn">Full Sidebar</button>
  `;
  actions.querySelector('#m-auto-enhance-btn').addEventListener('click', runAutoEnhance);
  actions.querySelector('#m-all-filters-btn').addEventListener('click', () => setMobileMode(false));
  container.appendChild(actions);
}

// ─── Tab 2: AgX HDR (zentone 0.3 Mobile Workbench) ───

function renderAgxTab(container) {
  container.innerHTML = '';
  const m = state.sourceMeta;
  const badgeBar = document.createElement('div');
  badgeBar.className = 'm-badge-bar';
  const pills = [
    m.format ? m.format.toUpperCase() : null,
    m.is_hdr ? 'HDR 16-BIT' : 'SDR',
    m.has_gain_map ? 'GAIN MAP' : null,
    state.display.canvas_color_space === 'display_p3' ? 'DISPLAY-P3' : 'sRGB',
  ].filter(Boolean);
  badgeBar.innerHTML = pills.map(t => `<span class="meta-pill ${t.includes('HDR') ? 'badge-hdr' : t.includes('P3') ? 'badge-p3' : ''}">${t}</span>`).join('');
  container.appendChild(badgeBar);

  const opsRow = document.createElement('div');
  opsRow.className = 'm-hscroll-pills';
  for (const op of MOBILE_AGX_OPS) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'm-pill-btn' + (state.display.method === op.id ? ' active' : '');
    btn.dataset.agxOp = op.id;
    btn.textContent = op.label;
    btn.addEventListener('click', () => {
      state.display.method = op.id;
      if (op.id === 'agx_punchy') { state.display.power = [1.35, 1.35, 1.35]; state.display.saturation = 1.4; }
      else if (op.id === 'agx_golden') { state.display.power = [1.2, 1.2, 1.2]; state.display.saturation = 0.9; state.display.slope = [1.12, 1.0, 0.88]; }
      else if (op.id === 'agx_default' || op.id === 'auto') { state.display.power = [1, 1, 1]; state.display.saturation = 1; state.display.slope = [1, 1, 1]; state.display.exposure_ev = 0; }
      refreshSourceBadges();
      refreshDisplayCurve();
      renderAgxTab(container);
      scheduleRender();
    });
    opsRow.appendChild(btn);
  }
  container.appendChild(opsRow);

  // Touch scrubbers for AgX Custom CDL parameters
  container.appendChild(buildTouchScrubber({
    id: 'm-agx-ev', label: 'AgX Exposure', min: -3, max: 3, step: 0.05, identity: 0, unit: 'EV',
    getValue: () => state.display.exposure_ev,
    onInput: v => { state.display.method = 'agx_custom'; state.display.exposure_ev = v; refreshDisplayCurve(); scheduleRender(); },
  }));
  container.appendChild(buildTouchScrubber({
    id: 'm-agx-pow', label: 'AgX Contrast Power', min: 0.6, max: 1.8, step: 0.05, identity: 1.0, unit: '',
    getValue: () => state.display.power[0],
    onInput: v => { state.display.method = 'agx_custom'; state.display.power = [v, v, v]; refreshDisplayCurve(); scheduleRender(); },
  }));
  container.appendChild(buildTouchScrubber({
    id: 'm-agx-sat', label: 'AgX Saturation', min: 0, max: 2, step: 0.05, identity: 1.0, unit: '',
    getValue: () => state.display.saturation,
    onInput: v => { state.display.method = 'agx_custom'; state.display.saturation = v; refreshDisplayCurve(); scheduleRender(); },
  }));

  const p3Row = document.createElement('div');
  p3Row.className = 'm-action-row';
  const p3Btn = document.createElement('button');
  p3Btn.type = 'button';
  p3Btn.className = 'm-pill-btn' + (state.display.canvas_color_space === 'display_p3' ? ' active' : '');
  p3Btn.textContent = state.display.canvas_color_space === 'display_p3' ? 'Display-P3: ON' : 'Display-P3: OFF';
  p3Btn.addEventListener('click', () => {
    state.display.canvas_color_space = state.display.canvas_color_space === 'display_p3' ? 'srgb' : 'display_p3';
    const dt = $('display-p3-toggle');
    if (dt) dt.checked = state.display.canvas_color_space === 'display_p3';
    refreshSourceBadges();
    renderAgxTab(container);
    scheduleRender();
  });
  p3Row.appendChild(p3Btn);
  container.appendChild(p3Row);
}

// ─── Tab 3: Film Looks ───

function renderLooksTab(container) {
  container.innerHTML = '';
  const row = document.createElement('div');
  row.className = 'm-hscroll-pills';
  for (const preset of FILM_PRESETS) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'm-pill-btn' + ((state.filmPreset || null) === preset.id ? ' active' : '');
    btn.dataset.cat = preset.cat;
    btn.textContent = preset.name;
    btn.addEventListener('click', () => {
      setActivePreset(preset.id);
      pushState();
      renderLooksTab(container);
      scheduleRender();
    });
    row.appendChild(btn);
  }
  container.appendChild(row);

  container.appendChild(buildTouchScrubber({
    id: 'm-look-intensity', label: 'Look Intensity', min: 0, max: 1, step: 0.05, identity: 1, unit: '',
    getValue: () => state.filmPresetIntensity,
    onInput: v => {
      state.filmPresetIntensity = v;
      const el = $('preset-intensity');
      if (el) el.value = v;
      const valEl = $('preset-intensity-val');
      if (valEl) valEl.textContent = v.toFixed(2);
      scheduleRender();
    },
    onCommit: () => pushState(),
  }));
}

// ─── Tab 4: Crop & Straighten (zenfilters.rotate + Aspect Pills) ───

function applyAspectCrop(ratio) {
  if (!ratio || !state.sourceWidth || !state.sourceHeight) {
    state.geometry.crop = { mode: 'none' };
    state.geometry.aspect_ratio = null;
    return;
  }
  const [rw, rh] = ratio;
  const target = rw / rh;
  const src = state.sourceWidth / state.sourceHeight;
  let w = 1, h = 1;
  if (src > target) {
    w = target / src;
  } else {
    h = src / target;
  }
  state.geometry.crop = { mode: 'percent', x: (1 - w) / 2, y: (1 - h) / 2, w, h };
  state.geometry.aspect_ratio = { mode: 'fixed', w: rw, h: rh };
}

function getCurrentStraightenDeg() {
  if (state.geometry.rotation?.mode === 'arbitrary') return state.geometry.rotation.degrees || 0;
  return 0;
}

function renderCropTab(container) {
  container.innerHTML = '';

  const degScrubber = buildTouchScrubber({
    id: 'm-straighten',
    label: 'Straighten',
    min: -45,
    max: 45,
    step: 0.5,
    identity: 0,
    unit: '°',
    getValue: () => getCurrentStraightenDeg(),
    onInput: (deg) => {
      lastStraightenDeg = deg;
      const c = $('detail-canvas');
      if (c) c.style.transform = Math.abs(deg) > 0.05 ? `rotate(${(-deg).toFixed(1)}deg)` : '';
    },
    onCommit: (deg) => {
      lastStraightenDeg = deg;
      if (Math.abs(deg) < 0.05) {
        state.geometry.rotation = { mode: 'none' };
      } else {
        state.geometry.rotation = { mode: 'arbitrary', degrees: deg, border: 'crop' };
      }
      scheduleRender();
    },
  });
  container.appendChild(degScrubber);

  // Cardinal rotate + Flip + Reset buttons
  const btnRow = document.createElement('div');
  btnRow.className = 'm-action-row';
  const curCard = state.geometry.rotation?.mode === 'cardinal' ? state.geometry.rotation.degrees : 0;
  btnRow.innerHTML = `
    <button type="button" class="m-pill-btn" id="m-rot-ccw">&#x21B6; 90°</button>
    <button type="button" class="m-pill-btn" id="m-rot-cw">&#x21B7; 90°</button>
    <button type="button" class="m-pill-btn ${state.geometry.flip_h ? 'active' : ''}" id="m-flip-h">Flip H</button>
    <button type="button" class="m-pill-btn ${state.geometry.flip_v ? 'active' : ''}" id="m-flip-v">Flip V</button>
    <button type="button" class="m-pill-btn" id="m-geo-reset">Reset</button>
  `;
  const rotateCard = delta => {
    const next = (curCard + delta + 360) % 360;
    state.geometry.rotation = next === 0 ? { mode: 'none' } : { mode: 'cardinal', degrees: next };
    renderCropTab(container);
    scheduleRender();
  };
  btnRow.querySelector('#m-rot-ccw').addEventListener('click', () => rotateCard(270));
  btnRow.querySelector('#m-rot-cw').addEventListener('click', () => rotateCard(90));
  btnRow.querySelector('#m-flip-h').addEventListener('click', () => {
    state.geometry.flip_h = !state.geometry.flip_h;
    renderCropTab(container);
    scheduleRender();
  });
  btnRow.querySelector('#m-flip-v').addEventListener('click', () => {
    state.geometry.flip_v = !state.geometry.flip_v;
    renderCropTab(container);
    scheduleRender();
  });
  btnRow.querySelector('#m-geo-reset').addEventListener('click', () => {
    state.geometry.crop = { mode: 'none' };
    state.geometry.aspect_ratio = null;
    state.geometry.rotation = { mode: 'none' };
    state.geometry.flip_h = false;
    state.geometry.flip_v = false;
    renderCropTab(container);
    scheduleRender();
  });
  container.appendChild(btnRow);

  // Aspect ratio pills
  const aspectRow = document.createElement('div');
  aspectRow.className = 'm-hscroll-pills';
  const curAspect = state.geometry.aspect_ratio?.mode === 'fixed'
    ? `${state.geometry.aspect_ratio.w}:${state.geometry.aspect_ratio.h}`
    : 'free';
  for (const p of ASPECT_PILLS) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'm-pill-btn' + (curAspect === p.id ? ' active' : '');
    btn.dataset.aspect = p.id;
    btn.textContent = p.label;
    btn.addEventListener('click', () => {
      applyAspectCrop(p.ratio);
      renderCropTab(container);
      scheduleRender();
    });
    aspectRow.appendChild(btn);
  }
  container.appendChild(aspectRow);
}

// ─── Tab 5: Mobile Export Sheet ───

function scheduleMobileExportPreview() {
  if (mobilePreviewTimer) clearTimeout(mobilePreviewTimer);
  mobilePreviewTimer = setTimeout(async () => {
    mobilePreviewTimer = null;
    const statsEl = $('m-export-stats');
    if (!state.sourceImage || !statsEl) return;
    statsEl.textContent = 'Estimating...';
    try {
      const res = await sendToWorker('encode_preview', {
        adjustments: getFilterAdjustments(),
        format: mobileExportFmt,
        options: { quality: mobileExportQuality },
        film_preset: state.filmPreset,
        geometry: state.geometry,
        display: state.display,
        policy: buildExportPolicyPayload(),
      });
      const kb = (res.size / 1024).toFixed(1);
      const bpp = (res.size * 8 / Math.max(1, res.width * res.height)).toFixed(2);
      statsEl.textContent = `Preview ${res.width}×${res.height}: ${kb} KB · ${bpp} bpp`;
    } catch (e) {
      statsEl.textContent = `Preview unavailable (${e.message})`;
    }
  }, 180);
}

function renderExportTab(container) {
  container.innerHTML = '';

  const fmtRow = document.createElement('div');
  fmtRow.className = 'm-hscroll-pills';
  for (const fmt of MOBILE_FORMATS) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'm-pill-btn' + (mobileExportFmt === fmt.id ? ' active' : '');
    btn.dataset.exportFmt = fmt.id;
    btn.textContent = fmt.label;
    btn.addEventListener('click', () => {
      mobileExportFmt = fmt.id;
      renderExportTab(container);
      scheduleMobileExportPreview();
    });
    fmtRow.appendChild(btn);
  }
  container.appendChild(fmtRow);

  if (mobileExportFmt !== 'png') {
    container.appendChild(buildTouchScrubber({
      id: 'm-export-q', label: 'Quality', min: 20, max: 100, step: 1, identity: 85, unit: '',
      getValue: () => mobileExportQuality,
      onInput: v => { mobileExportQuality = Math.round(v); scheduleMobileExportPreview(); },
    }));
  }

  const hdrRow = document.createElement('div');
  hdrRow.className = 'm-action-row';
  hdrRow.innerHTML = `
    <select id="m-hdr-select" class="m-select" aria-label="HDR export mode">
      <option value="preserve" ${state.exportPolicy.hdr_mode === 'preserve' ? 'selected' : ''}>HDR: Preserve</option>
      <option value="tonemap" ${state.exportPolicy.hdr_mode === 'tonemap' ? 'selected' : ''}>HDR: AgX SDR</option>
      <option value="reconstruct" ${state.exportPolicy.hdr_mode === 'reconstruct' ? 'selected' : ''}>HDR: UltraHDR GainMap</option>
      <option value="strip" ${state.exportPolicy.hdr_mode === 'strip' ? 'selected' : ''}>HDR: Strip</option>
    </select>
    <span id="m-export-stats" class="m-export-stats">Tap format to preview size</span>
  `;
  hdrRow.querySelector('#m-hdr-select').addEventListener('change', e => {
    state.exportPolicy.hdr_mode = e.target.value;
    scheduleMobileExportPreview();
  });
  container.appendChild(hdrRow);

  const goRow = document.createElement('div');
  goRow.className = 'm-action-row';
  goRow.innerHTML = `
    <button type="button" class="m-pill-btn primary" id="m-download-btn" style="flex:1">Download ${mobileExportFmt.toUpperCase()}</button>
    <button type="button" class="m-pill-btn" id="m-more-export-btn">More / Srcset…</button>
  `;
  goRow.querySelector('#m-more-export-btn').addEventListener('click', () => openExportModal());
  goRow.querySelector('#m-download-btn').addEventListener('click', async () => {
    if (!state.sourceImage) return;
    const fmt = MOBILE_FORMATS.find(f => f.id === mobileExportFmt) || MOBILE_FORMATS[0];
    showInfo(`Exporting ${fmt.label}...`);
    try {
      const [res] = await exportPool.run([{
        type: 'export',
        data: {
          adjustments: getFilterAdjustments(),
          format: fmt.id,
          width: state.sourceWidth,
          height: state.sourceHeight,
          options: { quality: mobileExportQuality },
          film_preset: state.filmPreset,
          geometry: state.geometry,
          display: state.display,
          policy: buildExportPolicyPayload(),
        },
      }]);
      const blob = new Blob([res.data], { type: res.mime || fmt.mime });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `zenpipe-export.${fmt.ext}`;
      a.click();
      URL.revokeObjectURL(url);
      showInfo(`Saved ${fmt.label} (${(res.size / 1024).toFixed(0)} KB)`);
    } catch (e) {
      showError(`Export failed: ${e.message}`);
    }
  });
  container.appendChild(goRow);
  scheduleMobileExportPreview();
}

// ─── Auto Enhance (shared across Mobile & Desktop) ───

export async function runAutoEnhance() {
  if (!state.sourceImage) {
    showInfo('Open or pick a photo first.');
    return;
  }
  try {
    const res = await sendToWorker('auto_enhance', {});
    const nested = res.adjustments || {};
    for (const node of state.sliderNodes) {
      const nodeParams = nested[node.id];
      for (const p of node.params) {
        if (nodeParams && nodeParams[p.paramName] !== undefined) {
          state.adjustments[p.adjustKey] = nodeParams[p.paramName];
          state.touchedSliders.add(p.adjustKey);
        }
      }
    }
    syncDOMToState();
    pushState();
    renderActiveMobileTab();
    scheduleRender();
    showInfo('Auto-enhanced (Ctrl+Z or Reset to undo)');
  } catch (e) {
    showError(`Auto-enhance failed: ${e.message}`);
  }
}

// ─── Tab switcher & Mode toggle ───

function renderActiveMobileTab() {
  const body = $('mobile-sheet-body');
  if (!body) return;
  document.querySelectorAll('.m-tab-btn').forEach(btn => {
    const active = btn.dataset.mTab === activeTab;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-selected', String(active));
  });
  if (activeTab === 'adjust') renderAdjustTab(body);
  else if (activeTab === 'agx') renderAgxTab(body);
  else if (activeTab === 'looks') renderLooksTab(body);
  else if (activeTab === 'crop') renderCropTab(body);
  else if (activeTab === 'export') renderExportTab(body);
}

export function setMobileMode(enabled) {
  document.body.classList.toggle('mobile-mode', enabled);
  const btn = $('layout-mode-toggle');
  if (btn) {
    btn.textContent = enabled ? 'Desktop' : 'Mobile';
    btn.title = enabled ? 'Switch to Desktop sidebar layout' : 'Switch to Touch-Native Mobile layout';
  }
  if (enabled) {
    applyDetent('half');
    renderActiveMobileTab();
  }
}

export function initMobileView() {
  const params = new URLSearchParams(location.search);
  const forceMobile = params.get('mobile') === '1';
  const forceDesktop = params.get('desktop') === '1';
  const startMobile = forceMobile || (!forceDesktop && window.innerWidth < 768);

  initSheetHandle();

  document.querySelectorAll('.m-tab-btn').forEach(btn => {
    btn.addEventListener('click', () => {
      activeTab = btn.dataset.mTab;
      if (sheetDetent === 'collapsed') applyDetent('half');
      renderActiveMobileTab();
    });
  });

  $('layout-mode-toggle')?.addEventListener('click', () => {
    setMobileMode(!document.body.classList.contains('mobile-mode'));
  });

  $('auto-btn')?.addEventListener('click', runAutoEnhance);

  window.addEventListener('zenpipe:source-meta', () => {
    if (document.body.classList.contains('mobile-mode')) renderActiveMobileTab();
  });

  setMobileMode(startMobile);
}
