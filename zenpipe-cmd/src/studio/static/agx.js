// zentone AgX Display Lab — interactive split curtain, live CDL sliders,
// zebra highlight-clip overlay, Path-to-White response curve & RGB histogram.
window.AgxLab = (function () {
  let splitPct = 50;
  let lastData = null;
  let renderTimer = null;

  const SLIDERS = [
    "exposure_ev", "saturation",
    "slope_r", "slope_g", "slope_b",
    "power_r", "power_g", "power_b",
    "offset_r", "offset_g", "offset_b",
    "source_peak", "diffuse_white",
  ];

  function el(id) { return document.getElementById(id); }

  function init(catalog) {
    const fSel = el("agxFixtureSelect");
    const lSel = el("agxLeftMethod");
    const rSel = el("agxRightMethod");

    populateFixtures(catalog.fixtures);

    lSel.innerHTML = "";
    rSel.innerHTML = "";
    for (const m of catalog.tonemap_methods) {
      lSel.add(new Option(`${m.label} (${m.family})`, m.id));
      rSel.add(new Option(`${m.label} (${m.family})`, m.id));
    }
    lSel.value = "agx_custom";
    rSel.value = "bt2408";

    const chips = el("agxPresetButtons");
    chips.innerHTML = "";
    for (const p of catalog.agx_presets) {
      const btn = document.createElement("button");
      btn.className = "btn btn-xs";
      btn.textContent = p.label.replace("AgX ", "");
      btn.addEventListener("click", () => {
        applyLook(p.look);
        lSel.value = "agx_custom";
        scheduleRender(true);
      });
      chips.appendChild(btn);
    }

    for (const key of SLIDERS) {
      const inp = el(`sl-${key}`);
      if (!inp) continue;
      inp.addEventListener("input", () => {
        syncSliderLabels();
        scheduleRender(false);
      });
    }
    [fSel, lSel, rSel, el("agxPrimaries"), el("agxGamut")].forEach((s) => {
      s.addEventListener("change", () => scheduleRender(true));
    });
    el("agxRenderBtn").addEventListener("click", () => scheduleRender(true));
    el("agxZebraToggle").addEventListener("change", drawZebraOverlay);

    initSplitDivider();
    syncSliderLabels();
  }

  function populateFixtures(fixtures) {
    const fSel = el("agxFixtureSelect");
    const prev = fSel.value;
    fSel.innerHTML = "";
    for (const f of fixtures) {
      if (f.kind === "still") {
        const tag = f.is_hdr ? " [HDR]" : f.has_gain_map ? " [UltraHDR]" : "";
        fSel.add(new Option(`${f.label}${tag}`, f.id));
      }
    }
    if (prev && [...fSel.options].some((o) => o.value === prev)) {
      fSel.value = prev;
    } else {
      fSel.value = "hdr_neon_sunset";
    }
  }

  function applyLook(look) {
    el("sl-exposure_ev").value = look.exposure_ev ?? 0;
    el("sl-saturation").value = look.saturation ?? 1;
    el("sl-slope_r").value = look.slope?.[0] ?? 1;
    el("sl-slope_g").value = look.slope?.[1] ?? 1;
    el("sl-slope_b").value = look.slope?.[2] ?? 1;
    el("sl-offset_r").value = look.offset?.[0] ?? 0;
    el("sl-offset_g").value = look.offset?.[1] ?? 0;
    el("sl-offset_b").value = look.offset?.[2] ?? 0;
    el("sl-power_r").value = look.power?.[0] ?? 1;
    el("sl-power_g").value = look.power?.[1] ?? 1;
    el("sl-power_b").value = look.power?.[2] ?? 1;
    syncSliderLabels();
  }

  function syncSliderLabels() {
    for (const key of SLIDERS) {
      const inp = el(`sl-${key}`);
      const lbl = el(`val-${key}`);
      if (!inp || !lbl) continue;
      const v = parseFloat(inp.value);
      lbl.textContent = (key === "source_peak" || key === "diffuse_white") ? String(Math.round(v)) : v.toFixed(2);
    }
  }

  function initSplitDivider() {
    const stage = el("agxSplitStage");
    const div = el("agxDivider");
    let dragging = false;

    function updateSplit(clientX) {
      const rect = stage.getBoundingClientRect();
      if (rect.width <= 0) return;
      splitPct = Math.max(0, Math.min(100, ((clientX - rect.left) / rect.width) * 100));
      el("agxLeftClip").style.clipPath = `inset(0 ${100 - splitPct}% 0 0)`;
      div.style.left = `${splitPct}%`;
      div.setAttribute("aria-valuenow", String(Math.round(splitPct)));
    }

    stage.addEventListener("pointerdown", (e) => {
      dragging = true;
      stage.setPointerCapture(e.pointerId);
      updateSplit(e.clientX);
    });
    stage.addEventListener("pointermove", (e) => {
      if (dragging) updateSplit(e.clientX);
    });
    stage.addEventListener("pointerup", () => { dragging = false; });
    stage.addEventListener("pointercancel", () => { dragging = false; });
  }

  function scheduleRender(immediate) {
    if (renderTimer) clearTimeout(renderTimer);
    renderTimer = setTimeout(render, immediate ? 0 : 90);
  }

  async function render() {
    window.StudioApp.setStatus("Rendering AgX...", "busy");
    const payload = {
      fixture_id: el("agxFixtureSelect").value || "hdr_neon_sunset",
      left_method: el("agxLeftMethod").value,
      right_method: el("agxRightMethod").value,
      source_peak_nits: parseFloat(el("sl-source_peak").value),
      diffuse_white_nits: parseFloat(el("sl-diffuse_white").value),
      target_peak_nits: parseFloat(el("sl-diffuse_white").value),
      target_primaries: el("agxPrimaries").value,
      gamut: el("agxGamut").value,
      agx_look: {
        exposure_ev: parseFloat(el("sl-exposure_ev").value),
        saturation: parseFloat(el("sl-saturation").value),
        slope: [
          parseFloat(el("sl-slope_r").value),
          parseFloat(el("sl-slope_g").value),
          parseFloat(el("sl-slope_b").value),
        ],
        offset: [
          parseFloat(el("sl-offset_r").value),
          parseFloat(el("sl-offset_g").value),
          parseFloat(el("sl-offset_b").value),
        ],
        power: [
          parseFloat(el("sl-power_r").value),
          parseFloat(el("sl-power_g").value),
          parseFloat(el("sl-power_b").value),
        ],
      },
    };
    try {
      const res = await fetch("/api/agx/compare", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);
      lastData = data;
      el("agxLeftImg").src = data.left.url;
      el("agxRightImg").src = data.right.url;
      el("agxLeftBadge").textContent = `${data.left.method} (${data.left.ms.toFixed(1)} ms)`;
      el("agxRightBadge").textContent = `${data.right.method} (${data.right.ms.toFixed(1)} ms)`;
      el("agxCompareTitle").textContent = `${data.left.method} vs ${data.right.method} — ${data.width}×${data.height} ${data.was_hdr ? "HDR" : "SDR"}`;
      el("agxRenderTiming").textContent = `${(data.left.ms + data.right.ms).toFixed(1)} ms`;
      el("agxClipStats").textContent = `Clip >=253: Left ${data.left.clip_pct.toFixed(2)}% | Right ${data.right.clip_pct.toFixed(2)}%`;

      drawCurveChart(data.left.curve, data.right.curve);
      drawHistogram(data.left.hist, data.right.hist);
      el("agxLeftImg").onload = drawZebraOverlay;
      window.StudioApp.setStatus("Ready", "ok");
    } catch (e) {
      window.StudioApp.setStatus(`AgX Error: ${e.message}`, "err");
    }
  }

  function drawZebraOverlay() {
    const canvas = el("agxZebraCanvas");
    const on = el("agxZebraToggle").checked;
    canvas.hidden = !on;
    if (!on) return;
    const img = el("agxLeftImg");
    if (!img.naturalWidth) return;
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    const ctx = canvas.getContext("2d");
    ctx.drawImage(img, 0, 0);
    const id = ctx.getImageData(0, 0, canvas.width, canvas.height);
    const d = id.data;
    for (let i = 0; i < d.length; i += 4) {
      const maxC = Math.max(d[i], d[i + 1], d[i + 2]);
      if (maxC >= 252) {
        const px = (i / 4) | 0;
        const x = px % canvas.width;
        const y = (px / canvas.width) | 0;
        const stripe = ((x + y) >> 2) & 1;
        d[i] = stripe ? 255 : 30;
        d[i + 1] = stripe ? 45 : 30;
        d[i + 2] = stripe ? 140 : 30;
        d[i + 3] = 190;
      } else {
        d[i + 3] = 0;
      }
    }
    ctx.putImageData(id, 0, 0);
  }

  function drawCurveChart(leftCurve, rightCurve) {
    const canvas = el("agxCurveCanvas");
    const ctx = canvas.getContext("2d");
    const W = canvas.width, H = canvas.height;
    const pad = { l: 34, r: 12, t: 12, b: 24 };
    const pw = W - pad.l - pad.r;
    const ph = H - pad.t - pad.b;

    ctx.clearRect(0, 0, W, H);
    ctx.fillStyle = "#0a0c11";
    ctx.fillRect(0, 0, W, H);

    // Grid lines
    ctx.strokeStyle = "#1e2636";
    ctx.lineWidth = 1;
    for (let ev = -10; ev <= 6; ev += 2) {
      const x = pad.l + ((ev + 10) / 16) * pw;
      ctx.beginPath(); ctx.moveTo(x, pad.t); ctx.lineTo(x, pad.t + ph); ctx.stroke();
      ctx.fillStyle = "#7a869e";
      ctx.font = "10px ui-monospace, monospace";
      ctx.fillText(`${ev >= 0 ? "+" : ""}${ev}`, x - 8, H - 7);
    }
    for (let yv = 0; yv <= 1; yv += 0.25) {
      const y = pad.t + (1 - yv) * ph;
      ctx.beginPath(); ctx.moveTo(pad.l, y); ctx.lineTo(pad.l + pw, y); ctx.stroke();
      ctx.fillStyle = "#7a869e";
      ctx.fillText(yv.toFixed(2), 3, y + 3);
    }

    function plotSeries(curve, idx, color, dashed) {
      if (!curve || !curve.length) return;
      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = dashed ? 1.5 : 2.1;
      if (dashed) ctx.setLineDash([4, 4]);
      ctx.beginPath();
      curve.forEach((row, i) => {
        const x = pad.l + ((row[0] + 10) / 16) * pw;
        const y = pad.t + (1 - row[idx]) * ph;
        if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      });
      ctx.stroke();
      ctx.restore();
    }

    // Plot Neutral (white), Saturated Red's R & G (shows path-to-white rise!), Green, Blue
    plotSeries(rightCurve, 1, "rgba(255,255,255,0.45)", true);
    plotSeries(rightCurve, 4, "rgba(248,113,113,0.45)", true);
    plotSeries(rightCurve, 5, "rgba(251,191,36,0.45)", true);

    plotSeries(leftCurve, 1, "#f8fafc", false);     // Neutral Luma
    plotSeries(leftCurve, 4, "#f87171", false);     // Sat Red -> R
    plotSeries(leftCurve, 5, "#fbbf24", false);     // Sat Red -> G (path-to-white desat!)
    plotSeries(leftCurve, 8, "#4ade80", false);     // Sat Green -> G
    plotSeries(leftCurve, 12, "#60a5fa", false);    // Sat Blue -> B
  }

  function drawHistogram(leftHist, rightHist) {
    const canvas = el("agxHistCanvas");
    const ctx = canvas.getContext("2d");
    const W = canvas.width, H = canvas.height;
    ctx.clearRect(0, 0, W, H);
    ctx.fillStyle = "#0a0c11";
    ctx.fillRect(0, 0, W, H);

    const maxBin = Math.max(1, ...leftHist.r, ...leftHist.g, ...leftHist.b);
    const bw = W / 64;
    const channels = [
      { arr: leftHist.r, color: "rgba(248,113,113,0.55)" },
      { arr: leftHist.g, color: "rgba(74,222,128,0.50)" },
      { arr: leftHist.b, color: "rgba(96,165,250,0.55)" },
    ];
    for (const ch of channels) {
      ctx.fillStyle = ch.color;
      ctx.beginPath();
      ctx.moveTo(0, H);
      for (let i = 0; i < 64; i++) {
        const norm = Math.log1p(ch.arr[i]) / Math.log1p(maxBin);
        ctx.lineTo(i * bw + bw * 0.5, H - norm * (H - 16));
      }
      ctx.lineTo(W, H);
      ctx.closePath();
      ctx.fill();
    }
    // Reference outline (neutral average)
    if (rightHist) {
      ctx.strokeStyle = "rgba(251,191,36,0.7)";
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      for (let i = 0; i < 64; i++) {
        const avg = (rightHist.r[i] + rightHist.g[i] + rightHist.b[i]) / 3;
        const norm = Math.log1p(avg) / Math.log1p(maxBin);
        const y = H - norm * (H - 16);
        if (i === 0) ctx.moveTo(i * bw, y); else ctx.lineTo(i * bw, y);
      }
      ctx.stroke();
    }
  }

  return { init, render, populateFixtures };
})();
