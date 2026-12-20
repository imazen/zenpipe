// Interactive Visual Node Graph Studio — SVG Bezier wires, draggable cards,
// 65+ searchable zennode/zenfilters palette, live per-node thumbnails & JSON sync.
window.GraphStudio = (function () {
  let catalog = null;
  let state = {
    nodes: [],      // Canonical graph.nodes array
    inputs: {},     // slot -> fixture_id
    positions: {},  // node.id -> {x, y}
    previews: {},   // node.id -> {url, width, height, ms}
    selectedId: null,
  };

  function el(id) { return document.getElementById(id); }

  function buildPresets(cat) {
    const hasSeine = cat.fixtures.some((f) => f.id === "seine_ultrahdr_jpg");
    return [
      {
        id: "hdr_agx_avif",
        label: "1. HDR 4000-nit PQ -> Custom AgX CDL -> Vignette -> AVIF",
        inputs: { hdr: "hdr_neon_sunset" },
        nodes: [
          { id: "src", decode: { input: "hdr" } },
          {
            id: "agx",
            from: "src",
            tone_map: {
              method: "agx_custom",
              target: "bt709",
              source_peak: { fixed: 4000.0 },
              white: 203.0,
              target_peak: 203.0,
              gamut: "compress",
              agx_look: {
                exposure_ev: 0.1,
                slope: [1.05, 1.0, 0.96],
                offset: [0.0, 0.0, 0.0],
                power: [1.22, 1.22, 1.22],
                saturation: 1.18,
              },
            },
          },
          { id: "vig", from: "agx", filter: { "zenfilters.vignette": { strength: 0.45, midpoint: 0.45 } } },
          { id: "out", from: "vig", encode: { output: "result", format: "avif", publication: "verified" } },
        ],
      },
      {
        id: "ultrahdr_agx_golden",
        label: "2. UltraHDR / HDR -> AgX Golden -> Resize -> JPEG",
        inputs: { photo: hasSeine ? "seine_ultrahdr_jpg" : "hdr_neon_sunset" },
        nodes: hasSeine
          ? [
              { id: "src", decode: { input: "photo" } },
              { id: "gm", from: "src", gain_map: { reconstruct: { rendition: "hdr" } } },
              { id: "tm", from: "gm", tone_map: { method: "agx_golden", target: "bt709", source_peak: { fixed: 1600.0 } } },
              { id: "sz", from: "tm", geometry: { constrain: { mode: "within", width: 640, height: 480 } } },
              { id: "out", from: "sz", encode: { output: "result", format: "jpeg" } },
            ]
          : [
              { id: "src", decode: { input: "photo" } },
              { id: "tm", from: "src", tone_map: { method: "agx_golden", target: "bt709", source_peak: { fixed: 4000.0 } } },
              { id: "sz", from: "tm", geometry: { constrain: { mode: "within", width: 512, height: 340 } } },
              { id: "out", from: "sz", encode: { output: "result", format: "jpeg" } },
            ],
      },
      {
        id: "composite_clarity",
        label: "3. Multi-Input Linear Watermark Composite + Clarity -> PNG",
        inputs: { bg: "p3_rotated_card", fg: "badge_rgba_png" },
        nodes: [
          { id: "bg", decode: { input: "bg" } },
          { id: "fg", decode: { input: "fg" } },
          { id: "comp", from: "bg", composite: { foreground: "fg", x: 20, y: 20, opacity: 0.92, blend: "source_over" } },
          { id: "clar", from: "comp", filter: { "zenfilters.clarity": { amount: 0.45 } } },
          { id: "out", from: "clar", encode: { output: "result", format: "png" } },
        ],
      },
      {
        id: "video_poster_webp",
        label: "4. Video Poster @ 330ms -> Vignette -> WebP",
        inputs: { clip: "video_neon_motion_webm" },
        nodes: [
          { id: "poster", decode: { input: "clip", select: { time_seconds: { numerator: 33, denominator: 100 } } } },
          { id: "vig", from: "poster", filter: { "zenfilters.vignette": { strength: 0.65, midpoint: 0.4 } } },
          { id: "out", from: "vig", encode: { output: "result", format: "webp" } },
        ],
      },
      {
        id: "video_stream_agx",
        label: "5. Streaming Video Resize + AgX Punchy -> VP8 WebM",
        inputs: { clip: "video_neon_motion_webm" },
        nodes: [
          { id: "src", decode: { input: "clip" } },
          { id: "sz", from: "src", geometry: { resize: { width: 240, height: 150, kernel: "robidoux" } } },
          { id: "tm", from: "sz", tone_map: { method: "agx_punchy" } },
          {
            id: "out",
            from: "tm",
            encode: {
              output: "result",
              format: "webm",
              video_codec: "vp8",
              sequence: {
                preserve: {
                  timing: { quantize_endpoints: { max_boundary_error: { numerator: 1, denominator: 1000 } } },
                  loops: { set: { plays: 1 } },
                },
              },
            },
          },
        ],
      },
      {
        id: "zensim_verify",
        label: "6. Perceptual ZensimA Quality-Verified JPEG (Target 86)",
        inputs: { card: "p3_rotated_card" },
        nodes: [
          { id: "src", decode: { input: "card" } },
          { id: "sz", from: "src", geometry: { constrain: { mode: "within", width: 320, height: 240 } } },
          {
            id: "out",
            from: "sz",
            encode: {
              output: "result",
              format: "jpeg",
              coding: { verify: { metric: "zensim_a", value: 86.0 } },
            },
          },
        ],
      },
    ];
  }

  let presets = [];

  function init(cat) {
    catalog = cat;
    presets = buildPresets(cat);

    const pSel = el("graphPresetSelect");
    pSel.innerHTML = "";
    for (const p of presets) {
      pSel.add(new Option(p.label, p.id));
    }

    el("catalogCountBadge").textContent = `${cat.registry_count} nodes`;
    renderPalette("");
    el("paletteSearch").addEventListener("input", (e) => renderPalette(e.target.value));

    el("graphLoadPresetBtn").addEventListener("click", () => {
      loadPreset(pSel.value);
      runPipeline();
    });
    pSel.addEventListener("change", () => {
      loadPreset(pSel.value);
      runPipeline();
    });
    el("graphAutoLayoutBtn").addEventListener("click", () => {
      autoLayout();
      renderGraph();
    });
    el("graphAddNodeBtn").addEventListener("click", () => {
      insertNodeTemplate("filter", { exposure: { stops: 0.4 } }, "exp");
    });
    el("graphRunBtn").addEventListener("click", runPipeline);
    el("graphSyncFromJsonBtn").addEventListener("click", syncFromJson);
    el("graphCopyJsonBtn").addEventListener("click", () => {
      if (navigator.clipboard) navigator.clipboard.writeText(el("graphJsonEditor").value);
    });

    loadPreset(presets[0].id);
  }

  function opKeyOf(node) {
    for (const k of ["decode", "canvas", "color_ingest", "color_space", "tone_map", "gain_map", "make_gain_map", "geometry", "filter", "composite", "encode"]) {
      if (node[k] !== undefined) return k;
    }
    return "unknown";
  }

  function parentsOf(node) {
    const ps = [];
    if (node.from) ps.push({ id: node.from, label: "in" });
    if (node.composite?.foreground) ps.push({ id: node.composite.foreground, label: "fg" });
    if (node.make_gain_map?.alternate) ps.push({ id: node.make_gain_map.alternate, label: "alt" });
    return ps;
  }

  function loadPreset(presetId) {
    const p = presets.find((x) => x.id === presetId) || presets[0];
    state.nodes = JSON.parse(JSON.stringify(p.nodes));
    state.inputs = JSON.parse(JSON.stringify(p.inputs));
    state.previews = {};
    state.selectedId = state.nodes[1]?.id || state.nodes[0]?.id || null;
    autoLayout();
    syncToJson();
    renderGraph();
    renderInspector();
  }

  function autoLayout() {
    const depth = {};
    for (const n of state.nodes) {
      const ps = parentsOf(n);
      depth[n.id] = ps.length ? Math.max(...ps.map((p) => (depth[p.id] ?? 0) + 1)) : 0;
    }
    const cols = {};
    for (const n of state.nodes) {
      const c = depth[n.id] || 0;
      const row = cols[c] || 0;
      cols[c] = row + 1;
      state.positions[n.id] = { x: 24 + c * 232, y: 24 + row * 172 };
    }
  }

  function toCanonicalGraphJson() {
    const nodesMap = {};
    const edges = [];
    for (const n of state.nodes) {
      const op = opKeyOf(n);
      const body = JSON.parse(JSON.stringify(n[op] || {}));
      if (op === "composite") {
        const fg = body.foreground;
        delete body.foreground;
        if (n.from) edges.push({ from: n.from, to: n.id, port: "canvas" });
        if (fg) edges.push({ from: fg, to: n.id, port: "foreground" });
      } else if (op === "make_gain_map") {
        const alt = body.alternate;
        delete body.alternate;
        if (n.from) edges.push({ from: n.from, to: n.id, port: "base" });
        if (alt) edges.push({ from: alt, to: n.id, port: "alternate" });
      } else if (n.from) {
        edges.push({ from: n.from, to: n.id });
      }
      nodesMap[n.id] = { [op]: body };
    }
    return { graph: { nodes: nodesMap, edges } };
  }

  function syncToJson() {
    el("graphJsonEditor").value = JSON.stringify(toCanonicalGraphJson(), null, 2);
  }

  function syncFromJson() {
    try {
      const parsed = JSON.parse(el("graphJsonEditor").value);
      if (parsed.graph && parsed.graph.nodes && !Array.isArray(parsed.graph.nodes) && Array.isArray(parsed.graph.edges)) {
        const incoming = {};
        for (const e of parsed.graph.edges) {
          const p = e.port || "input";
          if (!incoming[e.to]) incoming[e.to] = {};
          incoming[e.to][p] = e.from;
        }
        const arr = [];
        for (const [id, spec] of Object.entries(parsed.graph.nodes)) {
          const op = Object.keys(spec)[0];
          const body = JSON.parse(JSON.stringify(spec[op]));
          const inc = incoming[id] || {};
          const node = { id, [op]: body };
          if (op === "composite") {
            if (inc.canvas) node.from = inc.canvas;
            if (inc.foreground) body.foreground = inc.foreground;
          } else if (op === "make_gain_map") {
            if (inc.base) node.from = inc.base;
            if (inc.alternate) body.alternate = inc.alternate;
          } else if (inc.input) {
            node.from = inc.input;
          }
          arr.push(node);
        }
        state.nodes = arr;
        autoLayout();
        renderGraph();
        renderInspector();
        window.StudioApp.setStatus("Synced JSON -> Graph", "ok");
      } else {
        throw new Error('Expected Canonical JSON v1 {"graph": {"nodes": {...}, "edges": [...]}}');
      }
    } catch (e) {
      window.StudioApp.setStatus(`JSON Error: ${e.message}`, "err");
    }
  }

  function insertNodeTemplate(opKey, opBody, baseName) {
    let idx = state.nodes.length + 1;
    let id = `${baseName}_${idx}`;
    while (state.nodes.some((n) => n.id === id)) {
      idx++;
      id = `${baseName}_${idx}`;
    }
    // Insert right before the last encode node if present
    const encIdx = state.nodes.findIndex((n) => n.encode !== undefined);
    if (encIdx > 0) {
      const enc = state.nodes[encIdx];
      const prevFrom = enc.from;
      const newNode = { id, from: prevFrom, [opKey]: opBody };
      enc.from = id;
      state.nodes.splice(encIdx, 0, newNode);
    } else {
      const last = state.nodes[state.nodes.length - 1];
      const newNode = last ? { id, from: last.id, [opKey]: opBody } : { id, [opKey]: opBody };
      state.nodes.push(newNode);
    }
    state.selectedId = id;
    autoLayout();
    syncToJson();
    renderGraph();
    renderInspector();
  }

  function renderPalette(query) {
    const list = el("paletteList");
    const q = (query || "").trim().toLowerCase();
    list.innerHTML = "";

    const canonicalItems = [
      { id: "canonical.tone_map (AgX Custom)", group: "Canonical", onClick: () => insertNodeTemplate("tone_map", { method: "agx_custom", source_peak: { fixed: 4000.0 }, agx_look: { exposure_ev: 0.0, slope: [1, 1, 1], offset: [0, 0, 0], power: [1.15, 1.15, 1.15], saturation: 1.1 } }, "agx") },
      { id: "canonical.geometry (Resize)", group: "Canonical", onClick: () => insertNodeTemplate("geometry", { resize: { width: 320, height: 200, kernel: "robidoux" } }, "resize") },
      { id: "canonical.geometry (Constrain)", group: "Canonical", onClick: () => insertNodeTemplate("geometry", { constrain: { mode: "within", width: 400, height: 300 } }, "fit") },
      { id: "canonical.filter (Blur)", group: "Canonical", onClick: () => insertNodeTemplate("filter", { blur: { sigma: 1.6 } }, "blur") },
      { id: "canonical.filter (Sharpen)", group: "Canonical", onClick: () => insertNodeTemplate("filter", { sharpen: { amount: 1.2, radius: 1.0 } }, "sharp") },
      { id: "canonical.filter (Grayscale)", group: "Canonical", onClick: () => insertNodeTemplate("filter", { grayscale: {} }, "gray") },
    ];

    for (const item of canonicalItems) {
      if (q && !item.id.toLowerCase().includes(q) && !item.group.toLowerCase().includes(q)) continue;
      const b = document.createElement("button");
      b.className = "palette-item";
      b.innerHTML = `<span class="pi-id">${item.id}</span><span class="pi-meta">${item.group}</span>`;
      b.addEventListener("click", item.onClick);
      list.appendChild(b);
    }

    if (!catalog) return;
    for (const n of catalog.zennodes) {
      const hay = `${n.id} ${n.label} ${n.group} ${(n.tags || []).join(" ")}`.toLowerCase();
      if (q && !hay.includes(q)) continue;
      const b = document.createElement("button");
      b.className = "palette-item";
      b.innerHTML = `<span class="pi-id">${n.id}</span><span class="pi-meta">${n.group} &middot; ${n.params.length} params</span>`;
      b.addEventListener("click", () => {
        if (n.id.startsWith("zenfilters.")) {
          const defaults = {};
          for (const p of n.params) {
            if (p.default !== null && p.default !== undefined && p.kind !== "other") {
              defaults[p.name] = p.default;
            }
          }
          insertNodeTemplate("filter", { [n.id]: defaults }, n.id.split(".")[1] || "flt");
        } else if (n.id === "zenpipe.tonemap") {
          insertNodeTemplate("tone_map", { method: "agx_punchy" }, "tm");
        } else {
          window.StudioApp.setStatus(`Schema ${n.id} inspected (use Routes tab or zenfilters.* in DAG)`, "ok");
        }
      });
      list.appendChild(b);
    }
  }

  function renderGraph() {
    const container = el("graphNodes");
    container.innerHTML = "";
    for (const node of state.nodes) {
      const pos = state.positions[node.id] || { x: 24, y: 24 };
      const op = opKeyOf(node);
      const div = document.createElement("div");
      div.className = `g-node${state.selectedId === node.id ? " selected" : ""}`;
      div.style.left = `${pos.x}px`;
      div.style.top = `${pos.y}px`;
      div.dataset.nodeId = node.id;

      const summary = summarizeNode(node, op);
      const prev = state.previews[node.id];
      const thumbHtml = prev
        ? `<img class="g-node-thumb" src="${prev.url}" alt="${node.id} preview" /><div class="pi-meta">${prev.width}×${prev.height} &middot; ${prev.ms.toFixed(1)} ms</div>`
        : "";
      const hasIn = parentsOf(node).length > 0;
      const hasOut = op !== "encode";

      div.innerHTML = `
        ${hasIn ? '<span class="port port-in"></span>' : ""}
        ${hasOut ? '<span class="port port-out"></span>' : ""}
        <div class="g-node-head"><span>${node.id}</span><span class="g-node-op">${op}</span></div>
        <div class="g-node-body"><div>${summary}</div>${thumbHtml}</div>
      `;

      div.addEventListener("pointerdown", (e) => {
        state.selectedId = node.id;
        renderInspector();
        document.querySelectorAll(".g-node").forEach((elNode) => {
          elNode.classList.toggle("selected", elNode.dataset.nodeId === node.id);
        });
        const startX = e.clientX, startY = e.clientY;
        const origX = pos.x, origY = pos.y;
        div.setPointerCapture(e.pointerId);
        const onMove = (ev) => {
          pos.x = Math.max(8, origX + (ev.clientX - startX));
          pos.y = Math.max(8, origY + (ev.clientY - startY));
          div.style.left = `${pos.x}px`;
          div.style.top = `${pos.y}px`;
          drawEdges();
        };
        const onUp = () => {
          div.removeEventListener("pointermove", onMove);
          div.removeEventListener("pointerup", onUp);
        };
        div.addEventListener("pointermove", onMove);
        div.addEventListener("pointerup", onUp);
      });

      container.appendChild(div);
    }
    drawEdges();
  }

  function drawEdges() {
    const svg = el("graphEdges");
    let paths = "";
    for (const node of state.nodes) {
      const dst = state.positions[node.id];
      if (!dst) continue;
      const x2 = dst.x;
      const y2 = dst.y + 28;
      for (const p of parentsOf(node)) {
        const src = state.positions[p.id];
        if (!src) continue;
        const x1 = src.x + 196;
        const y1 = src.y + 28;
        const dx = Math.max(40, Math.abs(x2 - x1) * 0.5);
        const color = p.label === "fg" ? "#a875ff" : "#5b8cff";
        paths += `<path d="M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}" fill="none" stroke="${color}" stroke-width="2.2" stroke-opacity="0.85"/>`;
      }
    }
    svg.innerHTML = paths;
  }

  function summarizeNode(node, op) {
    if (op === "decode") return `slot: ${node.decode.input} -> ${state.inputs[node.decode.input] || "?"}`;
    if (op === "tone_map") return `${node.tone_map.method || "bt2408"} (${node.tone_map.target || "bt709"})`;
    if (op === "filter") return Object.keys(node.filter || {}).join(", ");
    if (op === "geometry") return Object.keys(node.geometry || {}).join(", ");
    if (op === "composite") return `over + ${node.composite.foreground} (${node.composite.blend || "source_over"})`;
    if (op === "encode") return `${node.encode.format}${node.encode.video_codec ? "/" + node.encode.video_codec : ""}`;
    return op;
  }

  function renderInspector() {
    const box = el("nodeInspector");
    const node = state.nodes.find((n) => n.id === state.selectedId);
    if (!node) {
      box.innerHTML = '<p class="muted">Select a node on the canvas.</p>';
      return;
    }
    const op = opKeyOf(node);
    box.innerHTML = "";

    const head = document.createElement("div");
    head.innerHTML = `<strong>${node.id}</strong> <span class="badge">${op}</span>`;
    box.appendChild(head);

    if (op === "decode" && catalog) {
      const slot = node.decode.input;
      const lbl = document.createElement("label");
      lbl.className = "inline-label";
      lbl.textContent = `Fixture bound to slot "${slot}"`;
      const sel = document.createElement("select");
      for (const f of catalog.fixtures) sel.add(new Option(f.label, f.id));
      sel.value = state.inputs[slot] || catalog.fixtures[0]?.id || "";
      sel.addEventListener("change", () => {
        state.inputs[slot] = sel.value;
        renderGraph();
      });
      box.append(lbl, sel);
    } else if (op === "tone_map" && catalog) {
      const lbl = document.createElement("label");
      lbl.className = "inline-label";
      lbl.textContent = "ToneMapMethod";
      const sel = document.createElement("select");
      for (const m of catalog.tonemap_methods) sel.add(new Option(m.label, m.id));
      sel.value = node.tone_map.method || "agx_default";
      sel.addEventListener("change", () => {
        node.tone_map.method = sel.value;
        syncToJson();
        renderGraph();
      });
      box.append(lbl, sel);
    } else if (op === "encode" && catalog) {
      const lbl = document.createElement("label");
      lbl.className = "inline-label";
      lbl.textContent = "Output Format";
      const sel = document.createElement("select");
      for (const f of [...catalog.still_formats, "webm", "mp4", "ivf"]) sel.add(new Option(f.toUpperCase(), f));
      sel.value = node.encode.format || "png";
      sel.addEventListener("change", () => {
        node.encode.format = sel.value;
        if (!["webm", "mp4", "ivf"].includes(sel.value)) delete node.encode.video_codec;
        syncToJson();
        renderGraph();
      });
      box.append(lbl, sel);
    }

    // Raw per-node JSON editor for full parameter control
    const rawLbl = document.createElement("label");
    rawLbl.className = "inline-label";
    rawLbl.textContent = "Node Parameters (JSON)";
    const ta = document.createElement("textarea");
    ta.className = "code-editor";
    ta.style.minHeight = "92px";
    ta.value = JSON.stringify(node[op], null, 2);
    ta.addEventListener("change", () => {
      try {
        node[op] = JSON.parse(ta.value);
        syncToJson();
        renderGraph();
      } catch (e) {
        window.StudioApp.setStatus(`Invalid node JSON: ${e.message}`, "err");
      }
    });
    box.append(rawLbl, ta);

    if (op !== "decode" && op !== "encode") {
      const del = document.createElement("button");
      del.className = "btn btn-xs";
      del.textContent = "Delete Node";
      del.addEventListener("click", () => {
        const upstream = node.from;
        for (const other of state.nodes) {
          if (other.from === node.id && upstream) other.from = upstream;
        }
        state.nodes = state.nodes.filter((n) => n.id !== node.id);
        state.selectedId = state.nodes[0]?.id || null;
        autoLayout();
        syncToJson();
        renderGraph();
        renderInspector();
      });
      box.appendChild(del);
    }
  }

  async function runPipeline() {
    window.StudioApp.setStatus("Running Canonical DAG...", "busy");
    const memMb = parseFloat(el("graphMemCap").value);
    const payload = {
      pipeline: toCanonicalGraphJson(),
      inputs: state.inputs,
      capture_previews: true,
      max_memory_bytes: Number.isFinite(memMb) && memMb > 0 ? Math.round(memMb * 1024 * 1024) : null,
    };
    try {
      const res = await fetch("/api/graph/run", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      if (!res.ok || data.error) throw new Error(data.error || `HTTP ${res.status}`);

      state.previews = data.node_previews || {};
      el("graphRunStats").textContent = `Completed in ${data.elapsed_ms.toFixed(1)} ms (${data.outputs.length} output)`;
      renderGraph();

      const outBox = el("graphOutputs");
      outBox.innerHTML = "";
      for (const o of data.outputs) {
        const card = document.createElement("div");
        card.className = "out-card";
        const media = o.mime.startsWith("video/")
          ? `<video src="${o.url}" controls loop muted playsinline></video>`
          : `<img src="${o.url}" alt="Pipeline output ${o.slot}" />`;
        const verify = o.verified_metric
          ? `<br/>IQA ${o.verified_metric}: score ${Number(o.verified_score).toFixed(2)} (q=${o.verified_quality})`
          : "";
        card.innerHTML = `
          ${media}
          <div class="out-meta">
            <strong>${o.slot}</strong> &middot; ${o.mime} &middot; ${o.width}×${o.height} &middot; ${(o.bytes / 1024).toFixed(1)} KiB${o.frames ? ` &middot; ${o.frames}f` : ""}${verify}
          </div>
        `;
        outBox.appendChild(card);
      }
      window.StudioApp.setStatus("Ready", "ok");
    } catch (e) {
      el("graphRunStats").textContent = `Error: ${e.message}`;
      window.StudioApp.setStatus(`DAG Error: ${e.message}`, "err");
    }
  }

  return { init, runPipeline, renderInspector };
})();
