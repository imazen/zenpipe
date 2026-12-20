// =====================================================================
// File Loading
// =====================================================================

import { $, state } from './state.js';
import { sendToWorker } from './worker-client.js';
import { exportPool } from './worker-pool.js';
import { renderOverview, renderDetail } from './render.js';
import { refreshSourceBadges, refreshDisplayCurve } from './display-panel.js';
import { BUILTIN_SAMPLES } from './sample-gallery.js';
import { showError } from './toasts.js';
import { resetHistory } from './history.js';

/**
 * Compute initial detail region based on viewport size, DPR, and image dimensions.
 * Centers the region with aspect ratio matching the viewport, clamped 4:3/3:4.
 */
function initRegion() {
  const detailWrap = $('detail-wrap');
  const vpW = detailWrap.clientWidth || 800;
  const vpH = detailWrap.clientHeight || 600;
  const vpAspect = vpW / vpH;
  const clampedAspect = Math.max(3 / 4, Math.min(4 / 3, vpAspect));
  const dpr = window.devicePixelRatio || 1;
  let regionW = Math.min(1, (vpW * dpr) / state.sourceWidth);
  let regionH = Math.min(1, ((vpW * dpr) / clampedAspect) / state.sourceHeight);
  // Clamp to avoid excessive render cost
  const maxPixels = 1920 * 1080;
  const regionPixels = (regionW * state.sourceWidth) * (regionH * state.sourceHeight);
  if (regionPixels > maxPixels) {
    const scale = Math.sqrt(maxPixels / regionPixels);
    regionW *= scale;
    regionH *= scale;
  }
  // Cap at 80% so region selector is always draggable
  regionW = Math.min(0.8, regionW);
  regionH = Math.min(0.8, regionH);
  state.region = { x: (1 - regionW) / 2, y: (1 - regionH) / 2, w: regionW, h: regionH };
}

export async function loadImage(file) {
  $('status').textContent = 'Loading...';
  // Show large loading message in the viewport
  $('dropzone').classList.add('hidden');
  $('editor-ui').classList.remove('hidden');
  $('loading-message').classList.add('active');

  // Send raw bytes to worker for decoding
  const buffer = await file.arrayBuffer();
  // The worker takes ownership of `buffer` (transfer); keep a copy for the
  // export pool's workers.
  state.sourceBytes = buffer.slice(0);
  state.imageEpoch++;
  state.nativeUpgraded = false;
  exportPool.shutdown();
  let result;
  try {
    result = await sendToWorker('init', { data: buffer });
  } catch (e) {
    $('loading-message').classList.remove('active');
    $('status').textContent = `Load error: ${e.message}`;
    showError(`Image decode failed: ${e.message}`);
    return;
  }

  state.sourceWidth = result.width;
  state.sourceHeight = result.height;
  state.sourceImage = true;
  resetHistory();
  initRegion();
  const be = result.backend === 'wasm' ? 'WASM' : 'mock';

  $('loading-message').classList.remove('active');
  $('status').textContent = `${state.sourceWidth}\u00d7${state.sourceHeight} \u2014 ${file.name} [${be}]`;

  renderOverview();
  renderDetail();

  // Phase 2: native decode upgrade (background)
  triggerNativeUpgrade(file.name, be);
}

/**
 * Trigger background native decode upgrade via zencodecs.
 * Replaces browser-decoded pixels with natively-decoded pixels + metadata.
 * Re-renders overview + detail when complete.
 */
async function triggerNativeUpgrade(label, backendLabel) {
  try {
    const result = await sendToWorker('upgrade', {});
    state.nativeUpgraded = true;
    state.sourceMeta = {
      format: result.format || null,
      is_hdr: Boolean(result.is_hdr),
      has_gain_map: Boolean(result.has_gain_map),
      has_icc: Boolean(result.has_icc),
      has_exif: Boolean(result.has_exif),
      has_xmp: Boolean(result.has_xmp),
    };
    refreshSourceBadges();
    refreshDisplayCurve();
    window.dispatchEvent(new CustomEvent('zenpipe:source-meta'));
    // Build metadata badges for the status bar
    const badges = [];
    if (result.format) badges.push(result.format.toUpperCase());
    if (result.is_hdr) badges.push('HDR');
    if (result.has_icc) badges.push('ICC');
    if (result.has_exif) badges.push('EXIF');
    if (result.has_xmp) badges.push('XMP');
    if (result.has_gain_map) badges.push('GAINMAP');
    const meta = badges.length > 0 ? ` [${badges.join(' ')}]` : '';
    $('status').textContent = `${state.sourceWidth}\u00d7${state.sourceHeight} \u2014 ${label} [${backendLabel}]${meta}`;

    // Re-render with natively-decoded source
    renderOverview();
    renderDetail();
  } catch {
    // Upgrade failed silently — browser decode preview remains active
  }
}

// =====================================================================
// Picsum Photo Picker
// =====================================================================

// Curated Picsum photos — chosen for color range, detail, and filter testing:
// 1015: river canyon, 1018: mountain lake, 1019: waterfall, 1039: autumn road,
// 1043: night city, 1047: flower macro, 1059: desert dunes, 1069: ocean sunset,
// 1074: portrait, 1080: city skyline, 164: forest canopy, 306: beach pier
const PICSUM_IDS = [1015, 1018, 1019, 1039, 1043, 1047, 1059, 1069, 1074, 1080, 164, 306];

async function loadBufferIntoEditor(buffer, label) {
  state.sourceBytes = buffer.slice(0);
  state.imageEpoch++;
  state.nativeUpgraded = false;
  exportPool.shutdown();
  const result = await sendToWorker('init', { data: buffer });
  state.sourceWidth = result.width;
  state.sourceHeight = result.height;
  state.sourceImage = true;
  resetHistory();
  initRegion();
  const be = result.backend === 'wasm' ? 'WASM' : 'mock';
  $('loading-message').classList.remove('active');
  $('status').textContent = `${state.sourceWidth}\u00d7${state.sourceHeight} \u2014 ${label} [${be}]`;
  renderOverview();
  renderDetail();
  triggerNativeUpgrade(label, be);
}

export async function loadBuiltinSample(sample, thumbEl) {
  document.querySelectorAll('.photo-thumb, .builtin-sample-card').forEach(t => t.classList.remove('loading-active'));
  thumbEl?.classList.add('loading-active');
  $('status').textContent = `Generating ${sample.name}...`;
  $('dropzone').classList.add('hidden');
  $('editor-ui').classList.remove('hidden');
  $('loading-message').classList.add('active');
  try {
    const buffer = await sample.generate();
    await loadBufferIntoEditor(buffer, sample.filename);
  } catch (e) {
    $('loading-message').classList.remove('active');
    $('status').textContent = `Failed to load sample: ${e.message}`;
    showError(`Sample failed: ${e.message}`);
  }
  thumbEl?.classList.remove('loading-active');
}

function picsumUrl(pid, w, h) {
  // Under COOP/COEP dev server, route via same-origin CORP-safe /picsum proxy.
  if (location.protocol.startsWith('http') && self.crossOriginIsolated) {
    return `/picsum/${pid}/${w}/${h}`;
  }
  return `https://picsum.photos/id/${pid}/${w}/${h}`;
}

export function buildPhotoPicker() {
  const container = $('sample-photos');
  const popover = $('popover-photos');

  // 1. Instant local COEP-safe built-in samples (including 16-bit HDR PQ)
  for (const sample of BUILTIN_SAMPLES) {
    const url = sample.thumbUrl();
    const makeCard = (compact) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'builtin-sample-card' + (compact ? ' compact' : '');
      btn.dataset.sampleId = sample.id;
      btn.innerHTML = `<img src="${url}" alt="${sample.name}" class="loaded"><span class="sample-badge">${sample.badge}</span><span class="sample-title">${sample.name}</span>`;
      btn.addEventListener('click', () => {
        if (compact) $('photo-picker-popover')?.classList.remove('open');
        loadBuiltinSample(sample, btn);
      });
      return btn;
    };
    container.appendChild(makeCard(false));
    if (popover) popover.appendChild(makeCard(true));
  }

  // 2. Curated Picsum photos (proxied same-origin under COOP/COEP)
  for (const pid of PICSUM_IDS) {
    const img = document.createElement('img');
    img.className = 'photo-thumb';
    img.src = picsumUrl(pid, 250, 188);
    img.alt = `Sample photo ${pid}`;
    img.dataset.picsumId = pid;
    img.addEventListener('load', () => img.classList.add('loaded'));
    img.addEventListener('click', () => loadPicsumPhoto(pid, img));
    container.appendChild(img);

    if (popover) {
      const img2 = document.createElement('img');
      img2.className = 'photo-thumb';
      img2.src = picsumUrl(pid, 200, 150);
      img2.alt = `Sample photo ${pid}`;
      img2.dataset.picsumId = pid;
      img2.addEventListener('load', () => img2.classList.add('loaded'));
      img2.addEventListener('click', () => {
        $('photo-picker-popover').classList.remove('open');
        loadPicsumPhoto(pid, img2);
      });
      popover.appendChild(img2);
    }
  }
}

export async function loadPicsumPhoto(pid, thumbEl) {
  const allThumbs = document.querySelectorAll('.photo-thumb, .builtin-sample-card');
  allThumbs.forEach(t => t.classList.remove('loading-active'));
  thumbEl.classList.add('loading-active');
  $('status').textContent = `Loading sample photo ${pid}...`;

  $('dropzone').classList.add('hidden');
  $('editor-ui').classList.remove('hidden');
  $('loading-message').classList.add('active');

  try {
    let resp = await fetch(picsumUrl(pid, 2500, 1875));
    if (!resp.ok && self.crossOriginIsolated) {
      resp = await fetch(`https://picsum.photos/id/${pid}/2500/1875`);
    }
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const buffer = await resp.arrayBuffer();
    await loadBufferIntoEditor(buffer, `picsum/${pid}`);
  } catch (e) {
    $('loading-message').classList.remove('active');
    $('status').textContent = `Failed to load photo: ${e.message}`;
    showError(`Failed to load photo: ${e.message}`);
    console.error('Picsum load failed:', e);
  }
  thumbEl.classList.remove('loading-active');
}
