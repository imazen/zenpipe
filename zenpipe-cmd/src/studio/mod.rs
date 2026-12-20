//! Interactive web studio served via `zenpipe serve --bind 0.0.0.0:3450`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero extra HTTP crate dependencies:
//! a lean multi-threaded HTTP/1.1 server supporting `Range: bytes=...` (`206 Partial Content`)
//! for native HTML5 `<video>` scrubbing, bounded LRU artifact caching, and embedded UI assets.

mod api_graph;
mod api_labs;
mod fixtures;

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU32;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zencodec::CodecSet;
use zencodecs::bundles;
use zencodecs::engine::Engine;

use crate::args::ServeArgs;
use fixtures::{FixtureEntry, build_builtin_fixtures};

const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_ARTIFACTS: usize = 64;

const INDEX_HTML: &str = include_str!("static/index.html");
const STYLES_CSS: &str = include_str!("static/styles.css");
const APP_JS: &str = include_str!("static/app.js");
const GRAPH_JS: &str = include_str!("static/graph.js");
const AGX_JS: &str = include_str!("static/agx.js");

pub(crate) struct ArtifactEntry {
    pub(crate) mime: String,
    pub(crate) bytes: Arc<Vec<u8>>,
}

struct ArtifactCache {
    map: HashMap<String, ArtifactEntry>,
    order: VecDeque<String>,
}

impl ArtifactCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn insert(&mut self, id: String, entry: ArtifactEntry) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(id.clone()) {
            e.insert(entry);
            return;
        }
        while self.order.len() >= MAX_ARTIFACTS {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        self.order.push_back(id.clone());
        self.map.insert(id, entry);
    }

    fn get(&self, id: &str) -> Option<(String, Arc<Vec<u8>>)> {
        self.map
            .get(id)
            .map(|e| (e.mime.clone(), Arc::clone(&e.bytes)))
    }
}

pub(crate) struct StudioState {
    pub(crate) engine: Arc<Engine>,
    pub(crate) fixtures: Vec<FixtureEntry>,
    uploads: Mutex<HashMap<String, FixtureEntry>>,
    artifacts: Mutex<ArtifactCache>,
    next_id: AtomicU64,
}

impl StudioState {
    fn new() -> Result<Self, String> {
        let set = bundles::register_all_enabled(CodecSet::new())
            .map_err(|e| format!("failed to register codecs: {e}"))?;
        let mut engine = Engine::new(set)
            .map_err(|e| format!("failed to build zencodecs Engine: {e}"))?
            .with_color_services(bundles::lcms_color_services());
        if let Ok(e2) = engine.clone().with_metric_scorer(
            Arc::new(zencodecs::iqa::ZensimAScorer),
            NonZeroU32::new(6).unwrap(),
        ) {
            engine = e2;
        }
        if let Ok(e2) = engine.clone().with_metric_scorer(
            Arc::new(zencodecs::iqa::Ssimulacra2Scorer),
            NonZeroU32::new(6).unwrap(),
        ) {
            engine = e2;
        }
        if let Ok(e2) = engine.clone().with_metric_scorer(
            Arc::new(zencodecs::iqa::ButteraugliMaxScorer),
            NonZeroU32::new(6).unwrap(),
        ) {
            engine = e2;
        }
        let engine = Arc::new(engine);
        let fixtures = build_builtin_fixtures(&engine)?;
        Ok(Self {
            engine,
            fixtures,
            uploads: Mutex::new(HashMap::new()),
            artifacts: Mutex::new(ArtifactCache::new()),
            next_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn store_artifact(&self, mime: impl Into<String>, bytes: Vec<u8>) -> String {
        let id = format!("a{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut guard = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert(
            id.clone(),
            ArtifactEntry {
                mime: mime.into(),
                bytes: Arc::new(bytes),
            },
        );
        id
    }

    pub(crate) fn get_artifact(&self, id: &str) -> Option<(String, Arc<Vec<u8>>)> {
        let guard = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(id)
    }

    pub(crate) fn get_input(&self, id: &str) -> Option<FixtureEntry> {
        if let Some(f) = self.fixtures.iter().find(|f| f.id == id) {
            return Some(f.clone());
        }
        let guard = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(id).cloned()
    }

    pub(crate) fn store_upload(&self, entry: FixtureEntry) {
        let mut guard = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= 16 {
            if let Some(k) = guard.keys().next().cloned() {
                guard.remove(&k);
            }
        }
        guard.insert(entry.id.clone(), entry);
    }

    pub(crate) fn all_fixtures(&self) -> Vec<FixtureEntry> {
        let mut out = self.fixtures.clone();
        let guard = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
        out.extend(guard.values().cloned());
        out
    }

    pub(crate) fn next_upload_id(&self) -> String {
        format!("upload_{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }
}

pub fn run(args: ServeArgs) -> ExitCode {
    eprintln!(
        "zenpipe studio: building startup fixtures (HDR PQ, UltraHDR, AV1/VP8 video, WebP anim)..."
    );
    let state = match StudioState::new() {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("error: failed to initialize zenpipe studio: {e}");
            return ExitCode::FAILURE;
        }
    };
    let listener = match TcpListener::bind(&args.bind) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: failed to bind {}: {e}", args.bind);
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "zenpipe studio listening on http://{} ({} built-in fixtures ready)",
        args.bind,
        state.fixtures.len()
    );

    for stream in listener.incoming() {
        match stream {
            Ok(sock) => {
                let st = Arc::clone(&state);
                std::thread::spawn(move || {
                    let _ = handle_connection(sock, &st);
                });
            }
            Err(e) => {
                eprintln!("accept error: {e}");
            }
        }
    }
    ExitCode::SUCCESS
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<HttpRequest>> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let parts: Vec<&str> = line
        .trim_end_matches(['\r', '\n'])
        .split_whitespace()
        .collect();
    if parts.len() < 2 {
        return Ok(None);
    }
    let method = parts[0].to_string();
    let raw_target = parts[1];
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_string();

    let mut headers = HashMap::new();
    loop {
        let mut hline = String::new();
        let hn = reader.read_line(&mut hline)?;
        if hn == 0 || hline == "\r\n" || hline == "\n" {
            break;
        }
        if let Some((k, v)) = hline.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > MAX_BODY_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request body exceeds 32 MiB limit",
        ));
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_json(stream: &mut TcpStream, status: u16, val: &serde_json::Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Error",
    };
    write_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &[],
        &bytes,
    )
}

fn write_binary_with_range(
    stream: &mut TcpStream,
    mime: &str,
    data: &[u8],
    range_header: Option<&str>,
) -> std::io::Result<()> {
    let total = data.len();
    if let Some(rh) = range_header
        && let Some(spec) = rh.strip_prefix("bytes=")
        && let Some((start_s, end_s)) = spec.split_once('-')
    {
        let start = start_s.trim().parse::<usize>().unwrap_or(0);
        let end = if end_s.trim().is_empty() {
            total.saturating_sub(1)
        } else {
            end_s
                .trim()
                .parse::<usize>()
                .unwrap_or(total.saturating_sub(1))
                .min(total.saturating_sub(1))
        };
        if start <= end && start < total {
            let slice = &data[start..=end];
            return write_response(
                stream,
                206,
                "Partial Content",
                mime,
                &[
                    ("Accept-Ranges", "bytes".to_string()),
                    ("Content-Range", format!("bytes {start}-{end}/{total}")),
                ],
                slice,
            );
        }
    }
    write_response(
        stream,
        200,
        "OK",
        mime,
        &[("Accept-Ranges", "bytes".to_string())],
        data,
    )
}

fn handle_connection(mut stream: TcpStream, state: &StudioState) -> std::io::Result<()> {
    let req = match read_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(()),
        Err(e) => {
            let err = serde_json::json!({"error": e.to_string()});
            return write_json(&mut stream, 400, &err);
        }
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => write_response(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            &[],
            INDEX_HTML.as_bytes(),
        ),
        ("GET", "/styles.css") => write_response(
            &mut stream,
            200,
            "OK",
            "text/css; charset=utf-8",
            &[],
            STYLES_CSS.as_bytes(),
        ),
        ("GET", "/app.js") => write_response(
            &mut stream,
            200,
            "OK",
            "application/javascript; charset=utf-8",
            &[],
            APP_JS.as_bytes(),
        ),
        ("GET", "/graph.js") => write_response(
            &mut stream,
            200,
            "OK",
            "application/javascript; charset=utf-8",
            &[],
            GRAPH_JS.as_bytes(),
        ),
        ("GET", "/agx.js") => write_response(
            &mut stream,
            200,
            "OK",
            "application/javascript; charset=utf-8",
            &[],
            AGX_JS.as_bytes(),
        ),
        ("GET", "/api/catalog") => write_json(&mut stream, 200, &api_graph::handle_catalog(state)),
        ("GET", "/api/audit") => write_json(&mut stream, 200, &api_labs::handle_audit()),
        ("POST", "/api/upload") => {
            let (code, val) = api_graph::handle_upload(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("POST", "/api/graph/run") => {
            let (code, val) = api_graph::handle_graph_run(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("POST", "/api/agx/compare") => {
            let (code, val) = api_labs::handle_agx_compare(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("POST", "/api/job/run") => {
            let (code, val) = api_labs::handle_job_run(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("POST", "/api/tiles/run") => {
            let (code, val) = api_labs::handle_tiles_run(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("POST", "/api/audit/probe") => {
            let (code, val) = api_labs::handle_audit_probe(state, &req.body);
            write_json(&mut stream, code, &val)
        }
        ("GET", p) if p.starts_with("/api/artifact/") => {
            let id = &p["/api/artifact/".len()..];
            if let Some((mime, bytes)) = state.get_artifact(id) {
                write_binary_with_range(
                    &mut stream,
                    &mime,
                    &bytes,
                    req.headers.get("range").map(String::as_str),
                )
            } else {
                write_json(
                    &mut stream,
                    404,
                    &serde_json::json!({"error": "artifact not found"}),
                )
            }
        }
        ("GET", p) if p.starts_with("/api/fixture/") => {
            let id = &p["/api/fixture/".len()..];
            if let Some(f) = state.get_input(id) {
                write_binary_with_range(
                    &mut stream,
                    &f.mime,
                    &f.bytes,
                    req.headers.get("range").map(String::as_str),
                )
            } else {
                write_json(
                    &mut stream,
                    404,
                    &serde_json::json!({"error": "fixture not found"}),
                )
            }
        }
        _ => write_json(&mut stream, 404, &serde_json::json!({"error": "not found"})),
    }
}

pub(crate) fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Err("invalid base64 character".to_string()),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 1 < vals.len() {
        out.push((vals[i] << 2) | (vals[i + 1] >> 4));
        if i + 2 < vals.len() {
            out.push((vals[i + 1] << 4) | (vals[i + 2] >> 2));
        }
        if i + 3 < vals.len() {
            out.push((vals[i + 2] << 6) | vals[i + 3]);
        }
        i += 4;
    }
    Ok(out)
}
