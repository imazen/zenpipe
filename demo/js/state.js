// =====================================================================
// Shared application state and constants
// =====================================================================

export const OVERVIEW_MAX = 512;
export const DETAIL_MAX = 800;
export const RENDER_DEBOUNCE_MS = 50;

export const state = {
  sourceImage: null,
  /** Copy of the loaded file's bytes, so export-pool workers can decode
   *  their own editor (the primary worker's copy is transferred away). */
  sourceBytes: null,
  /** Bumped on every image load; pool workers holding an older image
   *  are discarded (zenpipe#22). */
  imageEpoch: 0,
  /** Whether the primary worker's native (zencodecs) decode succeeded. */
  nativeUpgraded: false,
  sourceWidth: 0,
  sourceHeight: 0,
  region: { x: 0.25, y: 0.25, w: 0.5, h: 0.5 },
  adjustments: {},
  filmPreset: null,
  filmPresetIntensity: 1.0,
  sliderNodes: [],
  overviewRenderId: 0,
  detailRenderId: 0,
  lastChangedSliderKey: null,
  touchedSliders: new Set(),
  lastSafeAdjustments: {},
  sourceMeta: {
    format: null,
    is_hdr: false,
    has_gain_map: false,
    has_icc: false,
    has_exif: false,
    has_xmp: false,
  },
  geometry: {
    crop: { mode: 'none' },
    aspect_ratio: null,
    rotation: { mode: 'none' },
    flip_h: false,
    flip_v: false,
    orientation: 'none',
    padding: { top: 0, right: 0, bottom: 0, left: 0, bg_color: '#ffffff' },
  },
  display: {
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
  exportPolicy: {
    hdr_mode: 'preserve',
    colorspace: 'auto',
    transfer_function: 'auto',
    bit_depth: 0,
    keep_exif: true,
    keep_icc: true,
    keep_xmp: true,
    keep_cicp: true,
  },
};

/**
 * Translate UI `state.exportPolicy` into `zeneditor::ExportModel` policy patch JSON.
 */
export function buildExportPolicyPayload() {
  const p = state.exportPolicy;
  const kept = [];
  if (p.keep_exif) kept.push('exif');
  if (p.keep_icc) kept.push('icc');
  if (p.keep_xmp) kept.push('xmp');
  if (p.keep_cicp) kept.push('cicp');
  if (p.hdr_mode === 'preserve' || p.hdr_mode === 'reconstruct') kept.push('gain_map');
  let metadata_policy;
  if (p.keep_exif && p.keep_icc && p.keep_xmp && p.keep_cicp) {
    metadata_policy = 'preserve_all';
  } else if (kept.length === 0) {
    metadata_policy = 'strip_all';
  } else {
    metadata_policy = { keep: kept };
  }
  return {
    hdr_mode: p.hdr_mode,
    colorspace: p.colorspace,
    transfer_function: p.transfer_function,
    bit_depth: p.bit_depth,
    metadata_policy,
  };
}

export const $ = id => document.getElementById(id);

/**
 * Build nested adjustment format for the worker:
 * { "zenfilters.exposure": { "stops": 1.5 }, ... }
 * Only includes a node if at least one param differs from its identity.
 *
 * Handles three param kinds:
 * - number: value is a float
 * - boolean: value is true/false
 * - array_element: individual array indices are reassembled into arrays
 */
export function getFilterAdjustments() {
  const adj = {};
  for (const node of state.sliderNodes) {
    const nodeParams = {};
    const arrays = {}; // paramName → { values: [...], anyChanged: bool }
    let anyChanged = false;

    for (const p of node.params) {
      const val = state.adjustments[p.adjustKey];

      if (p.kind === 'array_element') {
        // Collect array elements; assemble after the loop
        if (!arrays[p.arrayParam]) {
          arrays[p.arrayParam] = {
            values: new Array(p.arraySize).fill(0),
            identities: new Array(p.arraySize).fill(0),
            anyChanged: false,
          };
        }
        const arr = arrays[p.arrayParam];
        arr.values[p.arrayIndex] = val;
        arr.identities[p.arrayIndex] = p.identity;
        if (Math.abs(val - p.identity) > 1e-6) arr.anyChanged = true;
      } else if (p.kind === 'boolean') {
        nodeParams[p.paramName] = val;
        if (val !== p.identity) anyChanged = true;
      } else {
        nodeParams[p.paramName] = val;
        if (Math.abs(val - p.identity) > 1e-6) anyChanged = true;
      }
    }

    // Assemble arrays into the node params
    for (const [paramName, arr] of Object.entries(arrays)) {
      nodeParams[paramName] = arr.values;
      if (arr.anyChanged) anyChanged = true;
    }

    if (anyChanged) adj[node.id] = nodeParams;
  }
  return adj;
}
