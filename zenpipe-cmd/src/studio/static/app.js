// Main Studio Controller — tab navigation, media upload, Video & Anim Lab,
// ImageJob / RIAPI / TilePyramidSink Lab, and Code Paths & Gap Audit.
window.StudioApp = (function () {
  let catalog = null;
  let auditData = null;
  let activeAuditFilter = "all";

  function el(id) { return document.getElementById(id); }

  function setStatus(msg, kind) {
    const pill = el("statusPill");
    if (!pill) return;
    pill.textContent = msg;
    pill.className = `pill${kind === "busy" ? " busy" : kind === "err" ? " err" : ""}`;
  }

  function initTabs() {
    const baseHost = `${window.location.protocol}//${window.location.hostname}`;
    const edLink = el("linkPhotoEditor");
    if (edLink) edLink.href = `${baseHost}:3451/`;
    const mobLink = el("linkMobileEditor");
    if (mobLink) mobLink.href = `${baseHost}:3451/?mobile=1`;
    const jxlLink = el("linkJxlStudio");
    if (jxlLink) jxlLink.href = `${baseHost}:3452/`;

    document.querySelectorAll(".tab").forEach((btn) => {
      btn.addEventListener("click", () => {
        const target = btn.dataset.tab;
        document.querySelectorAll(".tab").forEach((b) => {
          b.classList.toggle("active", b === btn);
          b.setAttribute("aria-selected", String(b === btn));
        });
        document.querySelectorAll(".tab-panel").forEach((p) => {
          p.classList.toggle("active", p.id === `tab-${target}`);
        });
        if (target === "agx" && !el("agxLeftImg").src) {
          window.AgxLab.render();
        }
      });
    });
  }

  function initUpload() {
    el("globalUpload").addEventListener("change", async (e) => {
      const file = e.target.files?.[0];
      if (!file) return;
      setStatus(`Uploading ${file.name}...`, "busy");
      const reader = new FileReader();
      reader.onload = async () => {
        const b64 = String(reader.result || "").split(",")[1] || "";
        try {
          const res = await fetch("/api/upload", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ name: file.name, mime: file.type || "application/octet-stream", data_base64: b64 }),
          });
          const data = await res.json();
          if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);
          catalog.fixtures.push(data.fixture);
          populateAllSelectors();
          window.AgxLab.populateFixtures(catalog.fixtures);
          window.GraphStudio.renderInspector();
          setStatus(`Uploaded ${file.name}`, "ok");
        } catch (err) {
          setStatus(`Upload failed: ${err.message}`, "err");
        }
      };
      reader.readAsDataURL(file);
    });
  }

  function populateAllSelectors() {
    const vSel = el("videoFixtureSelect");
    const jSel = el("jobFixtureSelect");
    const tSel = el("tilesFixtureSelect");
    vSel.innerHTML = "";
    jSel.innerHTML = "";
    tSel.innerHTML = "";
    for (const f of catalog.fixtures) {
      if (f.kind === "video" || f.kind === "animation") {
        vSel.add(new Option(`${f.label} (${f.frames || "?"}f)`, f.id));
      } else {
        jSel.add(new Option(f.label, f.id));
        tSel.add(new Option(f.label, f.id));
      }
    }
    if ([...jSel.options].some((o) => o.value === "p3_rotated_card")) {
      jSel.value = "p3_rotated_card";
      tSel.value = "p3_rotated_card";
    }
    updateVideoSourcePreview();
  }

  function updateVideoSourcePreview() {
    const fid = el("videoFixtureSelect").value;
    const f = catalog.fixtures.find((x) => x.id === fid);
    if (!f) return;
    const vid = el("videoSourcePlayer");
    const img = el("videoSourceImg");
    el("videoSourceMeta").textContent = `${f.mime} · ${f.width}×${f.height} · ${f.frames || "?"}f · ${(f.bytes / 1024).toFixed(1)} KiB`;
    if (f.mime.startsWith("video/")) {
      vid.hidden = false;
      img.hidden = true;
      vid.src = f.url;
    } else {
      vid.hidden = true;
      img.hidden = false;
      img.src = f.url;
    }
  }

  function initVideoLab() {
    const tSel = el("videoTargetSelect");
    tSel.innerHTML = "";
    for (const t of catalog.video_targets) {
      tSel.add(new Option(t.label, t.id));
    }
    el("videoFixtureSelect").addEventListener("change", updateVideoSourcePreview);
    el("videoPosterMs").addEventListener("input", (e) => {
      el("videoPosterMsVal").textContent = e.target.value;
    });

    el("videoTranscodeBtn").addEventListener("click", async () => {
      const fid = el("videoFixtureSelect").value;
      const target = catalog.video_targets.find((t) => t.id === el("videoTargetSelect").value) || catalog.video_targets[0];
      const w = parseInt(el("videoResizeW").value, 10) || 240;
      const h = Math.max(64, Math.round((w * 5) / 8) & ~1);
      const look = el("videoLookSelect").value;
      const memMb = parseFloat(el("videoMemMb").value) || 3;

      const steps = [{ decode: { input: "clip" } }];
      steps.push({ geometry: { resize: { width: w, height: h, kernel: "robidoux" } } });
      if (look === "agx_golden" || look === "agx_punchy") {
        steps.push({ tone_map: { method: look } });
      } else if (look === "vignette") {
        steps.push({ filter: { "zenfilters.vignette": { strength: 0.7, midpoint: 0.4 } } });
      } else if (look === "clarity") {
        steps.push({ filter: { "zenfilters.clarity": { amount: 0.45 } } });
      }
      const enc = {
        output: "out",
        format: target.format,
        sequence: {
          preserve: {
            timing: { quantize_endpoints: { max_boundary_error: { numerator: 1, denominator: 1000 } } },
            loops: { set: { plays: 1 } },
          },
        },
      };
      if (target.video_codec) enc.video_codec = target.video_codec;
      steps.push({ encode: enc });

      setStatus("Streaming video transcode...", "busy");
      const capBytes = Math.round(memMb * 1024 * 1024);
      try {
        const res = await fetch("/api/graph/run", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            pipeline: { steps },
            inputs: { clip: fid },
            capture_previews: false,
            max_memory_bytes: capBytes,
          }),
        });
        const data = await res.json();
        const fill = el("videoBudgetFill");
        if (!res.ok || data.error) {
          fill.style.width = "100%";
          fill.classList.add("over");
          el("videoBudgetText").textContent = `Refused under ${memMb} MB cap: ${data.error}`;
          setStatus("Budget Refused", "err");
          return;
        }
        const o = data.outputs[0];
        const vid = el("videoOutPlayer");
        const img = el("videoOutImg");
        el("videoOutMeta").textContent = `${o.mime} · ${o.width}×${o.height} · ${o.frames || "?"}f · ${(o.bytes / 1024).toFixed(1)} KiB · ${data.elapsed_ms.toFixed(0)} ms`;
        if (o.mime.startsWith("video/")) {
          vid.hidden = false;
          img.hidden = true;
          vid.src = o.url;
          vid.load();
        } else {
          vid.hidden = true;
          img.hidden = false;
          img.src = o.url;
        }
        fill.classList.remove("over");
        fill.style.width = "42%";
        el("videoBudgetText").textContent = `Passed O(1)-frame streaming within ${memMb} MB budget (${data.elapsed_ms.toFixed(0)} ms)`;
        setStatus("Ready", "ok");
      } catch (err) {
        setStatus(`Video error: ${err.message}`, "err");
      }
    });

    el("videoPosterBtn").addEventListener("click", async () => {
      const fid = el("videoFixtureSelect").value;
      const ms = parseInt(el("videoPosterMs").value, 10) || 0;
      setStatus("Extracting rational-timestamp poster...", "busy");
      try {
        const res = await fetch("/api/graph/run", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            pipeline: {
              steps: [
                { decode: { input: "clip", select: { time_seconds: { numerator: ms, denominator: 1000 } } } },
                { encode: { output: "poster", format: "png" } },
              ],
            },
            inputs: { clip: fid },
            capture_previews: false,
          }),
        });
        const data = await res.json();
        if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);
        const o = data.outputs[0];
        el("videoOutPlayer").hidden = true;
        el("videoOutImg").hidden = false;
        el("videoOutImg").src = o.url;
        el("videoOutMeta").textContent = `Poster @ ${ms}ms · ${o.width}×${o.height} PNG · ${data.elapsed_ms.toFixed(1)} ms`;
        setStatus("Ready", "ok");
      } catch (err) {
        setStatus(`Poster error: ${err.message}`, "err");
      }
    });
  }

  function initRoutesAndTiles() {
    el("jobRunBtn").addEventListener("click", async () => {
      setStatus("Running ImageJob + Trace...", "busy");
      try {
        const res = await fetch("/api/job/run", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            fixture_id: el("jobFixtureSelect").value,
            riapi: el("jobRiapiInput").value,
            orientation_mode: el("jobOrientSelect").value,
            gain_map_mode: el("jobGainMapSelect").value,
            format: el("jobFormatSelect").value,
            compare_orient: true,
          }),
        });
        const data = await res.json();
        if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);
        const p = data.primary;
        const a = data.alternate;
        const box = el("jobResultBox");
        box.innerHTML = `
          <div class="out-card">
            <img src="${p.url}" alt="Primary job output" />
            <div class="out-meta">
              <strong>Selected (${data.orientation_mode})</strong><br/>
              ${p.width}×${p.height} · ${(p.bytes / 1024).toFixed(1)} KiB · ${p.ms.toFixed(1)} ms<br/>
              Materializations: <strong>${p.materializations}</strong> · Peak ledger: <strong>${(p.peak_memory_bytes / 1024).toFixed(1)} KiB</strong>
            </div>
          </div>
          ${a ? `
          <div class="out-card">
            <img src="${a.url}" alt="Alternate orientation output" />
            <div class="out-meta">
              <strong>Alternate (${data.orientation_mode === "bake" ? "preserve_carrier" : "bake"})</strong><br/>
              ${a.width}×${a.height} · ${(a.bytes / 1024).toFixed(1)} KiB · ${a.ms.toFixed(1)} ms<br/>
              Materializations: <strong>${a.materializations}</strong> · Peak ledger: <strong>${(a.peak_memory_bytes / 1024).toFixed(1)} KiB</strong>
            </div>
          </div>` : ""}
        `;
        el("jobTraceSvgBox").innerHTML = p.trace_svg || "<p class='muted'>No trace SVG</p>";
        setStatus("Ready", "ok");
      } catch (err) {
        setStatus(`Job error: ${err.message}`, "err");
      }
    });

    el("tilesRunBtn").addEventListener("click", async () => {
      setStatus("Building Tile Pyramid...", "busy");
      try {
        const res = await fetch("/api/tiles/run", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            fixture_id: el("tilesFixtureSelect").value,
            layout: el("tilesLayoutSelect").value,
            tile_size: parseInt(el("tilesSizeInput").value, 10) || 128,
            skip_blanks: el("tilesSkipBlanks").checked,
          }),
        });
        const data = await res.json();
        if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);
        el("tilesSummary").innerHTML = `
          <strong>${data.layout.toUpperCase()}</strong> (${data.width}×${data.height}, ${data.levels.length} levels) ·
          Written: <strong>${data.tiles_written}</strong> · Skipped blanks: <strong>${data.tiles_skipped}</strong> ·
          Streaming buffer est: <strong>${(data.buffer_bytes_estimate / 1024).toFixed(1)} KiB</strong> · ${data.ms.toFixed(1)} ms
        `;
        const grid = el("tilesGrid");
        grid.innerHTML = "";
        for (const t of data.sample_tiles) {
          const card = document.createElement("div");
          card.className = "tile-card";
          card.innerHTML = `<img src="${t.url}" alt="${t.path}" /><span title="${t.path}">${t.path}</span>`;
          grid.appendChild(card);
        }
        setStatus("Ready", "ok");
      } catch (err) {
        setStatus(`Tiles error: ${err.message}`, "err");
      }
    });
  }

  function initAudit() {
    el("auditFilters").querySelectorAll(".chip").forEach((btn) => {
      btn.addEventListener("click", () => {
        activeAuditFilter = btn.dataset.filter;
        el("auditFilters").querySelectorAll(".chip").forEach((b) => b.classList.toggle("active", b === btn));
        renderAudit();
      });
    });
    el("auditSearch").addEventListener("input", renderAudit);
    renderAudit();
  }

  function renderAudit() {
    if (!auditData) return;
    const s = auditData.summary;
    el("auditSummaryBar").innerHTML = `
      <span class="status-tag st-newly_wired">Newly Wired: ${s.newly_wired}</span>
      <span class="status-tag st-wired">Wired: ${s.wired}</span>
      <span class="status-tag st-open_gap">Open Gaps: ${s.open_gaps}</span>
    `;
    const q = (el("auditSearch").value || "").trim().toLowerCase();
    const list = el("auditList");
    list.innerHTML = "";
    for (const item of auditData.items) {
      if (activeAuditFilter !== "all" && item.status !== activeAuditFilter) continue;
      const hay = `${item.title} ${item.location} ${item.detail}`.toLowerCase();
      if (q && !hay.includes(q)) continue;

      const card = document.createElement("article");
      card.className = "audit-card";
      const label = item.status === "newly_wired" ? "Newly Wired" : item.status === "wired" ? "Wired" : "Open Gap";
      card.innerHTML = `
        <div class="audit-card-head">
          <h3>${item.title}</h3>
          <span class="status-tag st-${item.status}">${label}</span>
        </div>
        <div class="loc-code">${item.location}</div>
        <p class="muted" style="margin:0">${item.detail}</p>
      `;
      if (item.probe_id) {
        const btn = document.createElement("button");
        btn.className = "btn btn-xs probe-btn";
        btn.textContent = "Run Live Probe";
        const out = document.createElement("div");
        out.className = "probe-output";
        out.hidden = true;
        btn.addEventListener("click", async () => {
          btn.disabled = true;
          btn.textContent = "Probing...";
          try {
            const res = await fetch("/api/audit/probe", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ probe_id: item.probe_id }),
            });
            const data = await res.json();
            out.hidden = false;
            out.innerHTML = `<div>[${data.passed ? "OK" : "FAIL"} · ${(data.ms || 0).toFixed(1)} ms] ${data.summary || data.error}</div>` +
              (data.preview_url ? `<img src="${data.preview_url}" alt="Probe preview" />` : "");
          } catch (err) {
            out.hidden = false;
            out.textContent = `Probe failed: ${err.message}`;
          } finally {
            btn.disabled = false;
            btn.textContent = "Run Live Probe";
          }
        });
        card.append(btn, out);
      }
      list.appendChild(card);
    }
  }

  async function boot() {
    initTabs();
    initUpload();
    setStatus("Loading catalog...", "busy");
    try {
      const [catRes, audRes] = await Promise.all([fetch("/api/catalog"), fetch("/api/audit")]);
      catalog = await catRes.json();
      auditData = await audRes.json();

      window.GraphStudio.init(catalog);
      window.AgxLab.init(catalog);
      populateAllSelectors();
      initVideoLab();
      initRoutesAndTiles();
      initAudit();

      // Auto-run default graph preset & AgX lab render for immediate visual feedback
      await window.GraphStudio.runPipeline();
      window.AgxLab.render();
      setStatus("Ready", "ok");
    } catch (err) {
      setStatus(`Boot error: ${err.message}`, "err");
    }
  }

  document.addEventListener("DOMContentLoaded", boot);
  return { setStatus };
})();
