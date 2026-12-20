use super::*;

// ─── Output formatters ───

#[cfg(feature = "std")]
impl PipelineTrace {
    /// Human-readable text summary of the pipeline.
    pub fn to_text(&self) -> String {
        let implicit = self.implicit_count();
        let mut out = if implicit > 0 {
            format!(
                "Pipeline Trace ({} nodes, {} implicit)\n",
                self.entries.len(),
                implicit
            )
        } else {
            format!("Pipeline Trace ({} nodes)\n", self.entries.len())
        };
        out.push_str(&"=".repeat(90));
        out.push('\n');

        for e in &self.entries {
            let prefix = if e.implicit { "*" } else { " " };

            let dims = if e.dims_changed() {
                format!(
                    "{}x{} -> {}x{}",
                    e.input_width, e.input_height, e.output_width, e.output_height
                )
            } else {
                format!("{}x{}", e.output_width, e.output_height)
            };

            let fmt = if e.format_changed() {
                format!(
                    "{} -> {}",
                    format_short(&e.input_format),
                    format_short(&e.output_format)
                )
            } else {
                format_short(&e.output_format)
            };

            let flags = if e.materializes { " [MAT]" } else { "" };

            let desc = if e.description.is_empty() {
                String::new()
            } else {
                format!("  {}", e.description)
            };

            out.push_str(&format!(
                "[{prefix}{:2}] {:<20} {:>20}  {}{}{}\n",
                e.trace_order, e.name, dims, fmt, flags, desc
            ));

            // Show origin (provenance) if present.
            if let Some(ref origin) = e.origin {
                out.push_str(&format!("        origin: {origin}\n"));
            }
            // Show conversion cost for implicit format conversions.
            if let Some(ref cost) = e.conversion_cost {
                out.push_str(&format!(
                    "        cost: effort={} loss={}\n",
                    cost.effort(),
                    cost.loss_rank()
                ));
            }
            // Show runtime notes indented below the entry.
            for note in &e.notes {
                out.push_str(&format!("        note: {note}\n"));
            }
        }

        out.push_str(&"=".repeat(90));
        out.push('\n');

        let format_changes = self.entries.iter().filter(|e| e.format_changed()).count();
        let alpha_changes = self.entries.iter().filter(|e| e.alpha_changed()).count();
        let materializations = self.entries.iter().filter(|e| e.materializes).count();
        out.push_str(&format!(
            "Format changes: {} | Alpha changes: {} | Materializations: {} | Implicit: {}\n",
            format_changes, alpha_changes, materializations, implicit
        ));

        out
    }

    /// Generate SVG visualization of the pipeline.
    pub fn to_svg(&self) -> String {
        use core::fmt::Write;
        let node_w = 240u32;
        let node_h = 80u32;
        let gap = 30u32;
        let margin = 20u32;
        let n = self.entries.len().max(1) as u32;
        let total_w = n * (node_w + gap) + margin * 2;
        let total_h = node_h + margin * 2 + 30;

        let mut s = String::with_capacity(4096);
        let _ = write!(
            s,
            "<svg xmlns='http://www.w3.org/2000/svg' width='{total_w}' height='{total_h}' \
             font-family='monospace' font-size='11'>"
        );
        let _ = write!(
            s,
            "<style>\
             rect{{rx:8;ry:8}} \
             .fmt{{fill:#666}} \
             .dim{{fill:#333;font-weight:bold}} \
             .name{{fill:#000;font-weight:bold;font-size:13px}} \
             .desc{{fill:#888;font-size:9px}} \
             .implicit rect{{stroke-dasharray:6,3}}\
             </style>"
        );

        for (i, e) in self.entries.iter().enumerate() {
            let x = margin + i as u32 * (node_w + gap);
            let y = margin;

            let fill = if e.materializes {
                "#ffe0e0"
            } else if e.format_changed() {
                "#fff3e0"
            } else {
                "#e8f5e9"
            };

            let stroke = if e.implicit { "#999" } else { "#ccc" };
            let dash = if e.implicit {
                " stroke-dasharray='6,3'"
            } else {
                ""
            };

            let _ = write!(
                s,
                "<rect x='{x}' y='{y}' width='{node_w}' height='{node_h}' \
                 fill='{fill}' stroke='{stroke}'{dash}/>"
            );

            let label = if e.implicit {
                format!("*{}", e.name)
            } else {
                e.name.clone()
            };
            let _ = write!(
                s,
                "<text x='{}' y='{}' class='name'>{label}</text>",
                x + 8,
                y + 16
            );

            let dims = if e.dims_changed() {
                format!(
                    "{}x{}->{}x{}",
                    e.input_width, e.input_height, e.output_width, e.output_height
                )
            } else {
                format!("{}x{}", e.output_width, e.output_height)
            };
            let _ = write!(
                s,
                "<text x='{}' y='{}' class='dim'>{dims}</text>",
                x + 8,
                y + 33
            );

            let fmt_text = if e.format_changed() {
                format!(
                    "{} -> {}",
                    format_short(&e.input_format),
                    format_short(&e.output_format)
                )
            } else {
                format_short(&e.output_format)
            };
            let _ = write!(
                s,
                "<text x='{}' y='{}' class='fmt'>{fmt_text}</text>",
                x + 8,
                y + 49
            );

            if !e.description.is_empty() {
                // Truncate long descriptions for SVG
                let desc = if e.description.len() > 35 {
                    format!("{}...", &e.description[..32])
                } else {
                    e.description.clone()
                };
                let _ = write!(
                    s,
                    "<text x='{}' y='{}' class='desc'>{desc}</text>",
                    x + 8,
                    y + 65
                );
            }

            if e.alpha_changed() {
                let label = if crate::format::format_has_alpha(&e.output_format) {
                    "+a"
                } else {
                    "-a"
                };
                let _ = write!(
                    s,
                    "<text x='{}' y='{}' fill='#e63946' font-weight='bold'>{label}</text>",
                    x + node_w - 30,
                    y + 16
                );
            }
        }

        // Draw edges from the graph topology.
        // Build a map from node graph-index (as u32) to trace_order for positioning.
        let index_to_order: hashbrown::HashMap<u32, usize> = self
            .entries
            .iter()
            .map(|e| (e.index as u32, e.trace_order))
            .collect();

        if !self.edges.is_empty() {
            // Use explicit edges from the graph.
            for edge in &self.edges {
                let Some(&from_order) = index_to_order.get(&edge.from) else {
                    continue;
                };
                let Some(&to_order) = index_to_order.get(&edge.to) else {
                    continue;
                };
                let from_entry = &self.entries[from_order];
                let x1 = margin + from_order as u32 * (node_w + gap) + node_w;
                let x2 = margin + to_order as u32 * (node_w + gap);
                let cy = margin + node_h / 2;

                let color = if from_entry.alpha_changed() {
                    "#e63946"
                } else if from_entry.format_changed() {
                    "#f4a261"
                } else {
                    "#999"
                };

                let dash = if edge.kind == "canvas" {
                    " stroke-dasharray='4,2'"
                } else {
                    ""
                };

                let _ = write!(
                    s,
                    "<line x1='{x1}' y1='{cy}' x2='{x2}' y2='{cy}' \
                     stroke='{color}' stroke-width='2'{dash}/>"
                );
            }
        } else {
            // Fallback: draw linear edges between adjacent entries.
            for (i, e) in self
                .entries
                .iter()
                .take(self.entries.len().saturating_sub(1))
                .enumerate()
            {
                let x1 = margin + i as u32 * (node_w + gap) + node_w;
                let x2 = margin + (i as u32 + 1) * (node_w + gap);
                let cy = margin + node_h / 2;

                let color = if e.alpha_changed() {
                    "#e63946"
                } else if e.format_changed() {
                    "#f4a261"
                } else {
                    "#999"
                };
                let _ = write!(
                    s,
                    "<line x1='{x1}' y1='{cy}' x2='{x2}' y2='{cy}' \
                     stroke='{color}' stroke-width='2'/>"
                );
            }
        }

        s.push_str("</svg>");
        s
    }
}

#[cfg(feature = "std")]
impl FullPipelineTrace {
    /// Human-readable multi-section text output.
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(2048);

        // RIAPI section
        if let Some(ref riapi) = self.riapi {
            out.push_str("RIAPI Trace\n");
            out.push_str(&"-".repeat(60));
            out.push('\n');
            out.push_str(&format!("Query: {}\n", riapi.querystring));

            if !riapi.keys.is_empty() {
                out.push_str("Keys:\n");
                for k in &riapi.keys {
                    let status = match &k.consumed_by {
                        Some(node) => format!("-> {node}"),
                        None => "UNCONSUMED".to_string(),
                    };
                    out.push_str(&format!("  {}={} {}\n", k.key, k.value, status));
                }
            }

            if !riapi.created_nodes.is_empty() {
                out.push_str("Nodes created:\n");
                for n in &riapi.created_nodes {
                    let identity = if n.is_identity { " [identity]" } else { "" };
                    out.push_str(&format!(
                        "  {} (keys: {}){}\n",
                        n.schema_id,
                        n.consumed_keys.join(", "),
                        identity
                    ));
                }
            }

            if !riapi.warnings.is_empty() {
                out.push_str("Warnings:\n");
                for w in &riapi.warnings {
                    out.push_str(&format!("  {w}\n"));
                }
            }
            out.push('\n');
        }

        // Bridge section
        if let Some(ref bridge) = self.bridge {
            out.push_str("Bridge Trace\n");
            out.push_str(&"-".repeat(60));
            out.push('\n');
            out.push_str(&format!(
                "Source dims: {}x{}\n",
                bridge.source_dims.0, bridge.source_dims.1
            ));

            if !bridge.decode_nodes.is_empty() {
                out.push_str(&format!(
                    "Decode nodes: {}\n",
                    bridge.decode_nodes.join(", ")
                ));
            }
            if !bridge.encode_nodes.is_empty() {
                out.push_str(&format!(
                    "Encode nodes: {}\n",
                    bridge.encode_nodes.join(", ")
                ));
            }
            out.push_str(&format!(
                "Pixel nodes: {} total\n",
                bridge.pixel_nodes.len()
            ));

            // DAG snapshots (show pipeline topology at each transformation step).
            if !bridge.snapshots.is_empty() {
                out.push_str("Pipeline DAG timeline:\n");
                for snap in &bridge.snapshots {
                    let node_labels: Vec<String> = snap
                        .nodes
                        .iter()
                        .map(|n| format!("{}(#{})", n.label, n.uid))
                        .collect();
                    out.push_str(&format!("  {}:", snap.label));
                    if !snap.reason.is_empty() {
                        out.push_str(&format!(" — {}", snap.reason));
                    }
                    out.push('\n');
                    out.push_str(&format!("    nodes: [{}]\n", node_labels.join(", ")));
                    if !snap.edges.is_empty() {
                        // Build UID → label lookup.
                        let uid_to_label: hashbrown::HashMap<u32, &str> = snap
                            .nodes
                            .iter()
                            .map(|n| (n.uid, n.label.as_str()))
                            .collect();
                        let edge_strs: Vec<String> = snap
                            .edges
                            .iter()
                            .map(|e| {
                                let from = uid_to_label.get(&e.from).copied().unwrap_or("?");
                                let to = uid_to_label.get(&e.to).copied().unwrap_or("?");
                                if e.kind == "canvas" {
                                    format!("{from} =canvas=> {to}")
                                } else {
                                    format!("{from} -> {to}")
                                }
                            })
                            .collect();
                        out.push_str(&format!("    edges: [{}]\n", edge_strs.join(", ")));
                    }
                }
            }

            if !bridge.steps.is_empty() {
                out.push_str("Steps:\n");
                for (i, step) in bridge.steps.iter().enumerate() {
                    out.push_str(&format!(
                        "  [{}] {} ({}) -> {}\n",
                        i,
                        step.kind,
                        step.source_nodes.join("+"),
                        step.produced_ops.join(", ")
                    ));
                    if !step.converter.is_empty() {
                        out.push_str(&format!("      converter: {}\n", step.converter));
                    }
                    for note in &step.notes {
                        out.push_str(&format!("      note: {note}\n"));
                    }
                }
            }
            out.push('\n');
        }

        // Graph section
        out.push_str(&self.graph.to_text());

        // Execution section
        if let Some(ref exec) = self.execution {
            out.push('\n');
            out.push_str("Execution Trace\n");
            out.push_str(&"-".repeat(60));
            out.push('\n');
            out.push_str(&format!(
                "Total: {:?} | Strips: {}\n",
                exec.total_duration, exec.total_strips
            ));
            for (phase, d) in &exec.phases {
                out.push_str(&format!("  phase {phase:?}: {d:?}\n"));
            }
            if let Some(s) = &exec.slowest_strip {
                out.push_str(&format!(
                    "  slowest strip: [{:2}] {} strip {} ({} rows) {:?}\n",
                    s.trace_order, s.node, s.event.strip_num, s.event.rows, s.event.duration
                ));
            }
            if !exec.memory.is_empty() {
                out.push_str(&format!(
                    "  peak memory (engine-accounted buffers): {} bytes over {} events\n",
                    exec.peak_memory_bytes,
                    exec.memory.len()
                ));
            }

            // Per-node timing (differential)
            let timed: Vec<_> = self
                .graph
                .entries
                .iter()
                .filter_map(|e| {
                    e.timing.as_ref().map(|t| {
                        let t = t.lock().unwrap_or_else(PoisonError::into_inner);
                        (e.name.clone(), e.trace_order, t.clone())
                    })
                })
                .collect();

            if !timed.is_empty() {
                out.push_str("Per-node timing (cumulative):\n");
                for (name, order, timing) in &timed {
                    out.push_str(&format!(
                        "  [{:2}] {:<20} {:>10?}  {} strips  {} bytes\n",
                        order,
                        name,
                        timing.total_duration,
                        timing.strip_count,
                        timing.bytes_processed
                    ));
                }
            }
        }

        out
    }

    /// Populate [`execution`](Self::execution) from the drained graph trace.
    ///
    /// Call after the pipeline has been fully pulled (the `NodeTiming`
    /// handles in `graph` are shared with the live `TracingSource`s, so the
    /// numbers are final once the output node returned `None`).
    pub fn finish_execution(&mut self) -> &ExecutionTrace {
        self.execution = Some(ExecutionTrace::from_graph(&self.graph));
        self.execution.as_ref().unwrap()
    }

    /// ASCII memory-over-time bar chart from the recorded
    /// [`MemorySnapshot`]s — needs [`TraceConfig::memory_timeline`] and a
    /// prior [`finish_execution`](Self::finish_execution). One row per
    /// event: timestamp, live bytes, bar scaled to the peak, event label.
    /// Empty string when nothing was recorded.
    pub fn memory_timeline(&self) -> String {
        let mut out = String::new();
        let Some(exec) = self.execution.as_ref() else {
            return out;
        };
        if exec.memory.is_empty() {
            return out;
        }
        const WIDTH: u64 = 40;
        let peak = exec.peak_memory_bytes.max(1);
        out.push_str(&format!(
            "Memory timeline (engine-accounted buffers, peak {} bytes)\n",
            exec.peak_memory_bytes
        ));
        for s in &exec.memory {
            let bar = (s.allocated_bytes.saturating_mul(WIDTH) / peak) as usize;
            out.push_str(&format!(
                "  {:>10?} {:>12} B ({:>2}) |{:<40}| {}\n",
                s.timestamp,
                s.allocated_bytes,
                s.allocation_count,
                "#".repeat(bar),
                s.event
            ));
        }
        out
    }

    /// ASCII per-strip timing chart, one row per strip per node — needs
    /// [`TraceConfig::strip_events`]. Empty string when nothing was recorded.
    pub fn strip_timing(&self) -> String {
        let mut out = String::new();
        let max = self
            .graph
            .entries
            .iter()
            .filter_map(|e| e.timing.as_ref())
            .flat_map(|t| {
                t.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .strips
                    .iter()
                    .map(|s| s.duration)
                    .collect::<Vec<_>>()
            })
            .max()
            .unwrap_or_default();
        if max.is_zero() {
            return out;
        }
        const WIDTH: u32 = 40;
        for e in &self.graph.entries {
            let Some(t) = e.timing.as_ref() else { continue };
            let t = t.lock().unwrap_or_else(PoisonError::into_inner);
            if t.strips.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "[{:2}] {} ({} strips)\n",
                e.trace_order,
                e.name,
                t.strips.len()
            ));
            for s in &t.strips {
                let bar =
                    ((s.duration.as_nanos() * u128::from(WIDTH)) / max.as_nanos().max(1)) as usize;
                out.push_str(&format!(
                    "  {:4} {:>4} rows {:>10?} |{}\n",
                    s.strip_num,
                    s.rows,
                    s.duration,
                    "#".repeat(bar)
                ));
            }
        }
        out
    }

    /// Generate JSON representation for programmatic analysis.
    pub fn to_json(&self) -> String {
        use core::fmt::Write;
        let mut s = String::with_capacity(4096);
        s.push('{');

        // RIAPI
        if let Some(ref riapi) = self.riapi {
            let _ = write!(s, "\"riapi\":{{\"querystring\":");
            json_string(&mut s, &riapi.querystring);
            s.push_str(",\"keys\":[");
            for (i, k) in riapi.keys.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str("{\"key\":");
                json_string(&mut s, &k.key);
                s.push_str(",\"value\":");
                json_string(&mut s, &k.value);
                s.push_str(",\"consumed_by\":");
                match &k.consumed_by {
                    Some(c) => json_string(&mut s, c),
                    None => s.push_str("null"),
                }
                s.push('}');
            }
            s.push_str("],\"nodes\":[");
            for (i, n) in riapi.created_nodes.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str("{\"schema_id\":");
                json_string(&mut s, &n.schema_id);
                let _ = write!(s, ",\"is_identity\":{}", n.is_identity);
                s.push('}');
            }
            s.push_str("]},");
        }

        // Graph entries
        s.push_str("\"graph\":[");
        for (i, e) in self.graph.entries.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push('{');
            let _ = write!(s, "\"order\":{}", e.trace_order);
            s.push_str(",\"name\":");
            json_string(&mut s, &e.name);
            let _ = write!(
                s,
                ",\"implicit\":{},\"materializes\":{}",
                e.implicit, e.materializes
            );
            s.push_str(",\"input\":{");
            s.push_str("\"format\":");
            json_string(&mut s, &format_short(&e.input_format));
            let _ = write!(s, ",\"w\":{},\"h\":{}", e.input_width, e.input_height);
            s.push_str("},\"output\":{\"format\":");
            json_string(&mut s, &format_short(&e.output_format));
            let _ = write!(s, ",\"w\":{},\"h\":{}", e.output_width, e.output_height);
            s.push('}');
            if !e.description.is_empty() {
                s.push_str(",\"description\":");
                json_string(&mut s, &e.description);
            }
            if let Some(t) = e.timing.as_ref() {
                let t = t.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = write!(
                    s,
                    ",\"timing\":{{\"total_us\":{},\"strips\":{},\"bytes\":{}}}",
                    t.total_duration.as_micros(),
                    t.strip_count,
                    t.bytes_processed
                );
                if !t.strips.is_empty() {
                    s.push_str(",\"strip_events\":[");
                    for (j, ev) in t.strips.iter().enumerate() {
                        if j > 0 {
                            s.push(',');
                        }
                        let _ = write!(
                            s,
                            "{{\"n\":{},\"rows\":{},\"us\":{},\"bytes\":{}}}",
                            ev.strip_num,
                            ev.rows,
                            ev.duration.as_micros(),
                            ev.bytes
                        );
                    }
                    s.push(']');
                }
            }
            s.push('}');
        }
        s.push(']');

        if let Some(exec) = &self.execution {
            let _ = write!(
                s,
                ",\"execution\":{{\"total_us\":{},\"strips\":{},\"phases\":[",
                exec.total_duration.as_micros(),
                exec.total_strips
            );
            for (i, (phase, d)) in exec.phases.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                let _ = write!(s, "{{\"phase\":\"{phase:?}\",\"us\":{}}}", d.as_micros());
            }
            s.push(']');
            if let Some(sl) = &exec.slowest_strip {
                let _ = write!(
                    s,
                    ",\"slowest_strip\":{{\"order\":{},\"node\":",
                    sl.trace_order
                );
                json_string(&mut s, &sl.node);
                let _ = write!(
                    s,
                    ",\"n\":{},\"us\":{}}}",
                    sl.event.strip_num,
                    sl.event.duration.as_micros()
                );
            }
            if !exec.memory.is_empty() {
                let _ = write!(
                    s,
                    ",\"memory\":{{\"peak_bytes\":{},\"snapshots\":[",
                    exec.peak_memory_bytes
                );
                for (i, m) in exec.memory.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    let _ = write!(
                        s,
                        "{{\"us\":{},\"bytes\":{},\"count\":{},\"event\":",
                        m.timestamp.as_micros(),
                        m.allocated_bytes,
                        m.allocation_count
                    );
                    json_string(&mut s, &m.event);
                    s.push('}');
                }
                s.push_str("]}");
            }
            s.push('}');
        }

        s.push('}');
        s
    }
}

// ─── Animated SVG ───

#[cfg(feature = "std")]
impl FullPipelineTrace {
    /// Generate an animated SVG showing pipeline transformation over time.
    ///
    /// Each `DagSnapshot` in `bridge.snapshots` becomes a frame. Nodes with
    /// the same UID slide to new positions; new nodes fade in; removed nodes
    /// fade out. Edges follow their endpoints. A timeline bar shows frame labels.
    ///
    /// Uses CSS `@keyframes` — no JavaScript required. Works in browsers and
    /// `feh`/`eog` for static frames.
    pub fn to_animated_svg(&self) -> String {
        use alloc::collections::BTreeMap;
        use core::fmt::Write;

        let snapshots: Vec<&DagSnapshot> = self
            .bridge
            .as_ref()
            .map(|b| b.snapshots.iter().collect())
            .unwrap_or_default();

        if snapshots.is_empty() {
            return String::from(
                "<svg xmlns='http://www.w3.org/2000/svg'><text>No snapshots</text></svg>",
            );
        }

        let node_w = 180u32;
        let node_h = 40u32;
        let gap_x = 30u32;
        let gap_y = 60u32;
        let margin = 30u32;
        let timeline_h = 50u32;
        let frame_dur_s = 2.0f32;
        let num_frames = snapshots.len();
        let total_dur = frame_dur_s * num_frames as f32;

        // Collect all unique UIDs across all snapshots for global positioning.
        let mut all_uids: Vec<u32> = Vec::new();
        for snap in &snapshots {
            for node in &snap.nodes {
                if !all_uids.contains(&node.uid) {
                    all_uids.push(node.uid);
                }
            }
        }

        // Find max nodes in any single snapshot for width.
        let max_nodes_per_snap = snapshots.iter().map(|s| s.nodes.len()).max().unwrap_or(1);
        let svg_w = margin * 2 + max_nodes_per_snap as u32 * (node_w + gap_x);
        let svg_h = margin * 2 + node_h + gap_y + timeline_h;

        let mut s = String::with_capacity(8192);
        let _ = writeln!(
            s,
            "<svg xmlns='http://www.w3.org/2000/svg' width='{svg_w}' height='{svg_h}' \
             font-family='monospace' font-size='11'>"
        );

        // Color map for node kinds.
        let kind_color = |kind: &str| -> &str {
            match kind {
                k if k.contains("Geometry") => "#e3f2fd",
                k if k.contains("Filter") => "#f3e5f5",
                k if k.contains("Encode") => "#fff3e0",
                k if k.contains("Decode") => "#e8f5e9",
                k if k.contains("implicit") => "#fafafa",
                _ => "#f5f5f5",
            }
        };

        // Build per-UID keyframes: for each frame, record (x, y, opacity).
        // A node's x is its position index * (node_w + gap_x), y is constant for linear.
        #[derive(Clone)]
        struct NodeFrame {
            x: u32,
            y: u32,
            opacity: f32,
            label: String,
            kind: String,
        }

        let mut uid_frames: BTreeMap<u32, Vec<Option<NodeFrame>>> = BTreeMap::new();
        for uid in &all_uids {
            uid_frames.insert(*uid, vec![None; num_frames]);
        }

        for (fi, snap) in snapshots.iter().enumerate() {
            for node in &snap.nodes {
                let x = margin + node.position as u32 * (node_w + gap_x);
                let y = margin;
                if let Some(frames) = uid_frames.get_mut(&node.uid) {
                    frames[fi] = Some(NodeFrame {
                        x,
                        y,
                        opacity: if node.removed { 0.3 } else { 1.0 },
                        label: node.label.clone(),
                        kind: node.kind.clone(),
                    });
                }
            }
        }

        // Generate CSS keyframes for each UID.
        let _ = writeln!(s, "<defs><style>");
        for (uid, frames) in &uid_frames {
            let _ = writeln!(s, "@keyframes n{uid} {{");
            for (fi, frame) in frames.iter().enumerate() {
                let pct_start = (fi as f32 / num_frames as f32 * 100.0) as u32;
                let pct_end = ((fi as f32 + 0.9) / num_frames as f32 * 100.0).min(100.0) as u32;
                let (x, y, opacity) = match frame {
                    Some(f) => (f.x, f.y, f.opacity),
                    None => (0, 0, 0.0), // not present in this frame
                };
                let _ = writeln!(
                    s,
                    "  {pct_start}%,{pct_end}% {{ transform:translate({x}px,{y}px); opacity:{opacity}; }}"
                );
            }
            let _ = writeln!(s, "}}");
        }

        // Timeline indicator animation.
        let _ = write!(s, "@keyframes timeline {{");
        for fi in 0..num_frames {
            let pct = (fi as f32 / num_frames as f32 * 100.0) as u32;
            let x = margin + fi as u32 * (svg_w - margin * 2) / num_frames.max(1) as u32;
            let _ = write!(s, " {pct}% {{ transform:translateX({x}px); }}");
        }
        let _ = writeln!(s, " }}");

        let _ = writeln!(
            s,
            ".node {{ animation-duration:{total_dur}s; animation-iteration-count:infinite; animation-timing-function:ease-in-out; }}"
        );
        let _ = writeln!(
            s,
            ".tmark {{ animation:timeline {total_dur}s infinite steps({num_frames}); }}"
        );
        let _ = writeln!(s, "rect.nb {{ rx:6; ry:6; stroke:#bbb; stroke-width:1; }}");
        let _ = writeln!(s, "</style></defs>");

        // Render nodes — each is a group with CSS animation.
        for (uid, frames) in &uid_frames {
            // Use the first visible frame for the label and color.
            let first_visible = frames.iter().flatten().next();
            let Some(fv) = first_visible else {
                continue;
            };
            let fill = kind_color(&fv.kind);
            let label = &fv.label;
            // Truncate label for display.
            let display_label = if label.len() > 22 {
                &label[..22]
            } else {
                label
            };

            let _ = writeln!(
                s,
                "<g class='node' style='animation-name:n{uid}'>\
                 <rect class='nb' x='0' y='0' width='{node_w}' height='{node_h}' fill='{fill}'/>\
                 <text x='6' y='15' font-weight='bold' font-size='10'>{display_label}</text>\
                 <text x='6' y='30' fill='#888' font-size='9'>#{uid}</text>\
                 </g>"
            );
        }

        // Timeline bar at bottom.
        let tl_y = svg_h - timeline_h;
        let _ = writeln!(
            s,
            "<rect x='{margin}' y='{tl_y}' width='{}' height='30' fill='#f0f0f0' rx='4'/>",
            svg_w - margin * 2
        );

        // Frame labels on timeline.
        for (fi, snap) in snapshots.iter().enumerate() {
            let x = margin + fi as u32 * (svg_w - margin * 2) / num_frames.max(1) as u32 + 4;
            let label = if snap.label.len() > 16 {
                &snap.label[..16]
            } else {
                &snap.label
            };
            let _ = writeln!(
                s,
                "<text x='{x}' y='{}' font-size='9' fill='#666'>{label}</text>",
                tl_y + 18
            );
        }

        // Animated timeline marker.
        let _ = writeln!(
            s,
            "<circle class='tmark' cx='0' cy='{}' r='5' fill='#e63946'/>",
            tl_y + 15
        );

        s.push_str("</svg>\n");
        s
    }
}

// ─── Helpers ───

/// Short human-readable format description.
pub fn format_short(fmt: &PixelFormat) -> String {
    let layout = match (fmt.layout().channels(), fmt.layout().bytes_per_pixel()) {
        (4, 4) => "RGBA8",
        (3, 3) => "RGB8",
        (4, 16) => "RGBAF32",
        (3, 12) => "RGBF32",
        (4, 8) => "RGBA16",
        (1, 1) => "Gray8",
        _ => "?",
    };
    let transfer = if crate::format::format_is_linear(fmt) {
        "Lin"
    } else {
        "sRGB"
    };
    let alpha = if crate::format::format_has_alpha(fmt) {
        " +a"
    } else {
        ""
    };
    format!("{layout} {transfer}{alpha}")
}

/// Map a NodeOp variant to a short name.
pub fn node_op_name(op: &crate::graph::NodeOp) -> &'static str {
    use crate::graph::NodeOp;
    match op {
        NodeOp::Source => "Source",
        NodeOp::Output => "Output",
        NodeOp::Layout { .. } => "Layout",
        NodeOp::LayoutComposite { .. } => "LayoutComposite",
        NodeOp::Crop { .. } => "Crop",
        NodeOp::Resize { .. } => "Resize",
        NodeOp::Constrain { .. } => "Constrain",
        NodeOp::ResizeAdvanced(_) => "ResizeAdvanced",
        NodeOp::Orient(_) => "Orient",
        NodeOp::AutoOrient(_) => "AutoOrient",
        NodeOp::PixelTransform(_) => "PixelTransform",
        NodeOp::Composite { .. } => "Composite",
        #[cfg(feature = "std")]
        NodeOp::Filter(_) => "Filter",
        #[cfg(feature = "std")]
        NodeOp::IccTransform { .. } => "IccTransform",
        #[cfg(all(feature = "std", feature = "tonemap"))]
        NodeOp::ToneMap(_) => "ToneMap",
        NodeOp::RemoveAlpha { .. } => "RemoveAlpha",
        NodeOp::AddAlpha => "AddAlpha",
        NodeOp::Overlay { .. } => "Overlay",
        NodeOp::Analyze(_) => "Analyze",
        NodeOp::CropWhitespace { .. } => "CropWhitespace",
        NodeOp::ExpandCanvas { .. } => "ExpandCanvas",
        NodeOp::ExtendCanvas { .. } => "ExtendCanvas",
        NodeOp::FillRect { .. } => "FillRect",
        NodeOp::Materialize { .. } => "Materialize",
    }
}

/// Generate a description string from a NodeOp's parameters.
pub fn node_op_description(op: &crate::graph::NodeOp) -> String {
    use crate::graph::NodeOp;
    match op {
        NodeOp::Source | NodeOp::Output => String::new(),
        NodeOp::Layout { filter, .. } => format!("{filter:?}"),
        NodeOp::LayoutComposite { filter, .. } => format!("composite {filter:?}"),
        NodeOp::Crop { x, y, w, h } => format!("({x},{y}) {w}x{h}"),
        NodeOp::Resize {
            w,
            h,
            filter,
            sharpen_percent,
        } => {
            let f = filter
                .map(|f| format!("{f:?}"))
                .unwrap_or_else(|| "Robidoux".into());
            let s = sharpen_percent
                .map(|p| format!(" sharpen={p:.0}%"))
                .unwrap_or_default();
            format!("-> {w}x{h} {f}{s}")
        }
        NodeOp::Constrain {
            mode,
            w,
            h,
            orientation,
            filter,
            unsharp_percent,
            ..
        } => {
            let f = filter
                .map(|f| format!("{f:?}"))
                .unwrap_or_else(|| "Robidoux".into());
            let orient = orientation
                .map(|o| format!(" orient={o}"))
                .unwrap_or_default();
            let s = unsharp_percent
                .map(|p| format!(" unsharp={p:.0}%"))
                .unwrap_or_default();
            let ww = w.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
            let hh = h.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
            format!("{mode:?} {ww}x{hh} {f}{orient}{s}")
        }
        NodeOp::ResizeAdvanced(config) => {
            format!("-> {}x{}", config.out_width, config.out_height)
        }
        NodeOp::Orient(o) => format!("{o:?}"),
        NodeOp::AutoOrient(exif) => format!("exif={exif}"),
        NodeOp::PixelTransform(_) => "pixel op".into(),
        NodeOp::Composite { fg_x, fg_y, .. } => format!("at ({fg_x},{fg_y})"),
        #[cfg(feature = "std")]
        NodeOp::Filter(_) => "filter pipeline".into(),
        #[cfg(feature = "std")]
        NodeOp::IccTransform { .. } => "ICC transform".into(),
        #[cfg(all(feature = "std", feature = "tonemap"))]
        NodeOp::ToneMap(tm) => format!("{:?} -> {:?}", tm.method, tm.target_primaries),
        NodeOp::RemoveAlpha { matte } => {
            format!("matte=#{:02x}{:02x}{:02x}", matte[0], matte[1], matte[2])
        }
        NodeOp::AddAlpha => String::new(),
        NodeOp::Overlay {
            x,
            y,
            width,
            height,
            opacity,
            ..
        } => {
            format!("{width}x{height} at ({x},{y}) opacity={opacity:.2}")
        }
        NodeOp::Analyze(_) => "content-adaptive".into(),
        NodeOp::CropWhitespace {
            threshold,
            percent_padding,
        } => {
            format!("threshold={threshold} padding={percent_padding:.1}%")
        }
        NodeOp::ExpandCanvas {
            left,
            top,
            right,
            bottom,
            ..
        } => {
            format!("L={left} T={top} R={right} B={bottom}")
        }
        NodeOp::ExtendCanvas {
            left,
            top,
            right,
            bottom,
            fill,
        } => {
            format!("L={left} T={top} R={right} B={bottom} fill={fill:?}")
        }
        NodeOp::FillRect { x1, y1, x2, y2, .. } => {
            format!("({x1},{y1})-({x2},{y2})")
        }
        NodeOp::Materialize { label, .. } => alloc::string::String::from(*label),
    }
}

/// Whether a NodeOp variant materializes (requires full-frame buffer).
pub fn node_op_materializes(op: &crate::graph::NodeOp) -> bool {
    use crate::graph::NodeOp;
    matches!(
        op,
        NodeOp::Orient(_)
            | NodeOp::AutoOrient(_)
            | NodeOp::CropWhitespace { .. }
            | NodeOp::Analyze(_)
            | NodeOp::FillRect { .. }
            | NodeOp::Materialize { .. }
    )
}

/// Escape and quote a string for JSON output.
#[cfg(feature = "std")]
fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => {
                use core::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
