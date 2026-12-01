use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::compact::{
    compact_with_mode, CallAction, CompactOptions, Message, Role, ToolResult, ToolUse,
};
use crate::metrics::{now_unix, record, MetricEvent};
use crate::scorer::ScorerMode;

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub bind_addr: String,
    pub upstream_override: Option<String>,
    pub prune_at_tokens: usize,
    pub prune_step_tokens: usize,
    pub keep_recent_messages: usize,
    pub scorer_mode: ScorerMode,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:4789".to_string(),
            upstream_override: None,
            prune_at_tokens: 80_000,
            prune_step_tokens: 30_000,
            keep_recent_messages: 8,
            scorer_mode: ScorerMode::Local,
        }
    }
}

#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct ProxyPruneStats {
    pub pruned: bool,
    pub pruned_results: usize,
    pub collapsed_edits: usize,
    pub pruned_images: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub elapsed_ms: u64,
}

/// Runs a zero-dependency, cache-aware HTTP/1.1 loopback proxy for Anthropic (`/v1/messages`)
/// and OpenAI (`/v1/chat/completions`, `/v1/responses`) clients.
pub fn run_proxy_server(cfg: ProxyConfig) -> Result<(), String> {
    let listener = TcpListener::bind(&cfg.bind_addr)
        .map_err(|e| format!("failed binding {}: {e}", cfg.bind_addr))?;
    let watermarks: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let cfg_arc = Arc::new(cfg);

    eprintln!(
        "tokencrunch proxy listening on http://{} (prune >= {}k tok, step +{}k tok, mode {:?})",
        cfg_arc.bind_addr,
        cfg_arc.prune_at_tokens / 1000,
        cfg_arc.prune_step_tokens / 1000,
        cfg_arc.scorer_mode
    );
    eprintln!("  Claude Code: ANTHROPIC_BASE_URL=http://{} claude", cfg_arc.bind_addr);
    eprintln!("  Codex/OpenAI: OPENAI_BASE_URL=http://{}/v1 codex", cfg_arc.bind_addr);

    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let cfg_c = Arc::clone(&cfg_arc);
        let wm_c = Arc::clone(&watermarks);
        std::thread::spawn(move || {
            let _ = handle_connection(stream, &cfg_c, &wm_c);
        });
    }
    Ok(())
}

fn handle_connection(
    mut stream: TcpStream,
    cfg: &ProxyConfig,
    watermarks: &Mutex<HashMap<String, usize>>,
) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);

    let mut request_line = String::new();
    if reader
        .read_line(&mut request_line)
        .map_err(|e| e.to_string())?
        == 0
    {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0].to_string();
    let path = parts[1].to_string();

    // Read headers
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut content_length: usize = 0;
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((key, val));
        }
    }

    // Health check endpoint
    if method == "GET" && (path == "/health" || path == "/") {
        let body = r#"{"status":"ok","service":"tokencrunch-proxy"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        return Ok(());
    }

    // Read request body
    let mut body_bytes = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        buf
    } else {
        Vec::new()
    };

    // Cache-aware live pruning when payload crosses threshold
    let prune_threshold_bytes = cfg.prune_at_tokens.saturating_mul(4);
    if method == "POST"
        && body_bytes.len() >= prune_threshold_bytes
        && (path.contains("/messages") || path.contains("/chat/completions"))
    {
        if let Ok(mut root) = serde_json::from_slice::<Value>(&body_bytes) {
            let conv_key = conversation_fingerprint(&root);
            let should_prune = {
                let map = watermarks.lock().unwrap();
                let last = map.get(&conv_key).copied().unwrap_or(0);
                body_bytes.len() >= last + cfg.prune_step_tokens.saturating_mul(4)
                    || last == 0
            };
            if should_prune {
                let prune_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let stats = if path.contains("/messages") {
                        prune_anthropic_payload(&mut root, cfg.keep_recent_messages, cfg.scorer_mode)
                    } else {
                        prune_openai_payload(&mut root, cfg.keep_recent_messages, cfg.scorer_mode)
                    };
                    (stats, root)
                }));
                if let Ok((stats, pruned_root)) = prune_res {
                    if stats.pruned {
                        if let Ok(new_bytes) = serde_json::to_vec(&pruned_root) {
                            let saved_bytes = body_bytes.len().saturating_sub(new_bytes.len());
                            let saved_tok = saved_bytes / 4;
                            eprintln!(
                                "[tokencrunch proxy] {} -> {} bytes (~{}k tok saved | {} results, {} edits, {} imgs) in {}ms",
                                body_bytes.len(),
                                new_bytes.len(),
                                saved_tok / 1000,
                                stats.pruned_results,
                                stats.collapsed_edits,
                                stats.pruned_images,
                                stats.elapsed_ms
                            );
                            record(
                                "proxy",
                                &MetricEvent::LivePrune {
                                    ts: now_unix(),
                                    pruned_results: stats.pruned_results,
                                    collapsed_edits: stats.collapsed_edits,
                                    pruned_images: stats.pruned_images,
                                    est_tokens_saved: saved_tok,
                                },
                            );
                            body_bytes = new_bytes;
                            if let Ok(mut map) = watermarks.lock() {
                                map.insert(conv_key, body_bytes.len());
                            }
                        }
                    }
                }
            }
        }
    }

    // Resolve upstream URL
    let upstream_base = cfg
        .upstream_override
        .as_deref()
        .unwrap_or_else(|| {
            if path.contains("/messages") {
                "https://api.anthropic.com"
            } else {
                "https://api.openai.com"
            }
        })
        .trim_end_matches('/');
    let target_url = format!("{upstream_base}{path}");

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(300))
        .build();
    let mut req = agent.request(&method, &target_url);
    for (k, v) in &headers {
        let kl = k.to_ascii_lowercase();
        if matches!(
            kl.as_str(),
            "host" | "content-length" | "transfer-encoding" | "connection" | "accept-encoding"
        ) {
            continue;
        }
        req = req.set(k, v);
    }

    let upstream_resp = if body_bytes.is_empty() {
        req.call()
    } else {
        req.send_bytes(&body_bytes)
    };

    let (status, status_text, resp) = match upstream_resp {
        Ok(r) => (r.status(), r.status_text().to_string(), r),
        Err(ureq::Error::Status(code, r)) => (code, r.status_text().to_string(), r),
        Err(ureq::Error::Transport(t)) => {
            let msg = format!("{{\"error\":\"tokencrunch proxy upstream error: {t}\"}}");
            let hdr = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                msg.len(),
                msg
            );
            let _ = stream.write_all(hdr.as_bytes());
            return Ok(());
        }
    };

    // Stream upstream response back chunk-by-chunk (preserves SSE real-time latency)
    let mut resp_hdr = format!("HTTP/1.1 {status} {status_text}\r\n");
    for name in resp.headers_names() {
        let nl = name.to_ascii_lowercase();
        if matches!(
            nl.as_str(),
            "transfer-encoding" | "content-length" | "connection" | "content-encoding"
        ) {
            continue;
        }
        for val in resp.all(&name) {
            resp_hdr.push_str(&format!("{name}: {val}\r\n"));
        }
    }
    resp_hdr.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
    stream.write_all(resp_hdr.as_bytes()).map_err(|e| e.to_string())?;

    let mut resp_reader = resp.into_reader();
    let mut chunk_buf = [0u8; 4096];
    loop {
        let n = resp_reader.read(&mut chunk_buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let prefix = format!("{n:x}\r\n");
        stream.write_all(prefix.as_bytes()).map_err(|e| e.to_string())?;
        stream.write_all(&chunk_buf[..n]).map_err(|e| e.to_string())?;
        stream.write_all(b"\r\n").map_err(|e| e.to_string())?;
        let _ = stream.flush();
    }
    let _ = stream.write_all(b"0\r\n\r\n");
    let _ = stream.flush();
    Ok(())
}

fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut sz_line = String::new();
        reader.read_line(&mut sz_line).map_err(|e| e.to_string())?;
        let hex = sz_line.trim().split(';').next().unwrap_or("0");
        let sz = usize::from_str_radix(hex, 16).unwrap_or(0);
        if sz == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        let mut chunk = vec![0u8; sz];
        reader.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn conversation_fingerprint(root: &Value) -> String {
    let model = root.get("model").and_then(|v| v.as_str()).unwrap_or("");
    let first_msg = root
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|arr| arr.first())
        .map(|v| serde_json::to_string(v).unwrap_or_default())
        .unwrap_or_default();
    let prefix: String = first_msg.chars().take(160).collect();
    format!("{model}:{prefix}")
}

/// Prunes an Anthropic `/v1/messages` request payload in-place while keeping 100% valid
/// `tool_use` ↔ `tool_result` pairing: superseded reads, old edit payloads, aged PNGs,
/// and Ettin-17M/128B scored irrelevant tool outputs.
pub fn prune_anthropic_payload(
    root: &mut Value,
    keep_recent: usize,
    mode: ScorerMode,
) -> ProxyPruneStats {
    let t0 = Instant::now();
    let bytes_before = serde_json::to_string(root).map(|s| s.len()).unwrap_or(0);
    let Some(msgs) = root.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        return ProxyPruneStats::default();
    };
    if msgs.len() <= keep_recent + 2 {
        return ProxyPruneStats::default();
    }

    // Build internal representation for semantic scoring + path tracking
    let mut internal = Vec::with_capacity(msgs.len());
    let mut latest_path_msg: HashMap<String, usize> = HashMap::new();
    let mut read_path_by_id: HashMap<String, (usize, String)> = HashMap::new();
    let mut result_is_error: HashMap<String, bool> = HashMap::new();

    for (idx, m) in msgs.iter().enumerate() {
        let role = m.get("role").and_then(|x| x.as_str()).unwrap_or("user");
        let mut text_parts = Vec::new();
        let mut tool_uses = Vec::new();
        let mut tool_results = Vec::new();

        if let Some(s) = m.get("content").and_then(|c| c.as_str()) {
            text_parts.push(s.to_string());
        } else if let Some(arr) = m.get("content").and_then(|c| c.as_array()) {
            for b in arr {
                let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match bt {
                    "text" => {
                        if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                            text_parts.push(t.to_string());
                        }
                    }
                    "tool_use" => {
                        let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                        if let Some(p) = extract_path_val(&input) {
                            let e = latest_path_msg.entry(p.clone()).or_insert(0);
                            *e = (*e).max(idx);
                            if is_read_name(&name) && !id.is_empty() {
                                read_path_by_id.insert(id.clone(), (idx, p));
                            }
                        }
                        tool_uses.push(ToolUse {
                            tool_use_id: id,
                            tool: name,
                            input,
                            text: None,
                            is_error: false,
                        });
                    }
                    "tool_result" => {
                        let tid = b
                            .get("tool_use_id")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let is_err = b.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false);
                        let txt = extract_content_text(b.get("content"));
                        if !tid.is_empty() {
                            result_is_error.insert(tid.clone(), is_err);
                        }
                        tool_results.push(ToolResult {
                            tool_use_id: tid,
                            text: txt,
                            is_error: is_err,
                        });
                    }
                    _ => {}
                }
            }
        }
        internal.push(Message {
            role: if role == "assistant" {
                Role::Assistant
            } else {
                Role::User
            },
            text: text_parts.join("\n"),
            tool_uses,
            tool_results,
            step_index: Some(idx),
        });
    }

    let opts = CompactOptions {
        preserve_recent_messages: keep_recent,
        ..Default::default()
    };
    let mut drop_ids: HashMap<String, String> = HashMap::new();
    if let Ok(comp) = compact_with_mode(&internal, None, &opts, mode) {
        for d in comp.decisions {
            if matches!(d.action, CallAction::DropCall | CallAction::DropResult) {
                drop_ids.insert(d.tool_use_id, d.tool);
            }
        }
    }

    let mut pruned_results = 0usize;
    let mut collapsed_edits = 0usize;
    let mut pruned_images = 0usize;
    let tail_start = msgs.len().saturating_sub(keep_recent);

    for (idx, m) in msgs.iter_mut().enumerate() {
        if idx >= tail_start {
            break;
        }
        let Some(arr) = m.get_mut("content").and_then(|c| c.as_array_mut()) else {
            continue;
        };
        for b in arr {
            let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if bt == "tool_result" {
                let tid = b
                    .get("tool_use_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let superseded = read_path_by_id.get(&tid).and_then(|(cidx, p)| {
                    latest_path_msg
                        .get(p)
                        .filter(|&&last| last > *cidx)
                        .map(|_| p.clone())
                });
                let dropped_tool = drop_ids.get(&tid).cloned();
                if superseded.is_none() && dropped_tool.is_none() {
                    continue;
                }
                let cur = extract_content_text(b.get("content"));
                if cur.len() < 300 || cur.starts_with("[pruned by tokencrunch") || cur.starts_with("[superseded by") {
                    continue;
                }
                let stub = if let Some(p) = superseded {
                    format!("[superseded by later read/edit of {p} · {} chars pruned by tokencrunch]", cur.len())
                } else {
                    format!("[pruned by tokencrunch · {} ({} chars)]", dropped_tool.unwrap_or_default(), cur.len())
                };
                if let Some(obj) = b.as_object_mut() {
                    obj.insert("content".to_string(), json!(stub));
                    pruned_results += 1;
                }
            } else if bt == "tool_use" {
                let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if !is_edit_or_write_name(&name) || *result_is_error.get(&id).unwrap_or(&false) {
                    continue;
                }
                let Some(inp) = b.get("input") else {
                    continue;
                };
                let raw_len = serde_json::to_string(inp).map(|s| s.len()).unwrap_or(0);
                if raw_len < 600 || inp.get("summary").is_some() {
                    continue;
                }
                let path = extract_path_val(inp).unwrap_or_else(|| "<file>".to_string());
                let summary = format!("[applied {name} to {path} ({raw_len}B collapsed by tokencrunch)]");
                if let Some(obj) = b.as_object_mut() {
                    obj.insert("input".to_string(), json!({"file_path": path, "summary": summary}));
                    collapsed_edits += 1;
                }
            }
        }
    }

    // Age out older vision images across all messages (keep latest 3 live)
    pruned_images += age_out_images(msgs, 3);

    let bytes_after = serde_json::to_string(root).map(|s| s.len()).unwrap_or(bytes_before);
    ProxyPruneStats {
        pruned: pruned_results > 0 || collapsed_edits > 0 || pruned_images > 0,
        pruned_results,
        collapsed_edits,
        pruned_images,
        bytes_before,
        bytes_after,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

/// Prunes an OpenAI `/v1/chat/completions` payload in-place while preserving `tool_call_id` pairs.
pub fn prune_openai_payload(
    root: &mut Value,
    keep_recent: usize,
    mode: ScorerMode,
) -> ProxyPruneStats {
    let t0 = Instant::now();
    let bytes_before = serde_json::to_string(root).map(|s| s.len()).unwrap_or(0);
    let Some(msgs) = root.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        return ProxyPruneStats::default();
    };
    if msgs.len() <= keep_recent + 2 {
        return ProxyPruneStats::default();
    }

    let mut internal = Vec::with_capacity(msgs.len());
    let mut latest_path_msg: HashMap<String, usize> = HashMap::new();
    let mut read_path_by_id: HashMap<String, (usize, String)> = HashMap::new();

    for (idx, m) in msgs.iter().enumerate() {
        let role = m.get("role").and_then(|x| x.as_str()).unwrap_or("user");
        match role {
            "assistant" => {
                let mut tool_uses = Vec::new();
                if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tcs {
                        let id = tc.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let args_str = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("{}");
                        let input: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
                        if let Some(p) = extract_path_val(&input) {
                            let e = latest_path_msg.entry(p.clone()).or_insert(0);
                            *e = (*e).max(idx);
                            if is_read_name(&name) && !id.is_empty() {
                                read_path_by_id.insert(id.clone(), (idx, p));
                            }
                        }
                        tool_uses.push(ToolUse {
                            tool_use_id: id,
                            tool: name,
                            input,
                            text: None,
                            is_error: false,
                        });
                    }
                }
                internal.push(Message {
                    role: Role::Assistant,
                    text: extract_content_text(m.get("content")),
                    tool_uses,
                    tool_results: vec![],
                    step_index: Some(idx),
                });
            }
            "tool" => {
                let tid = m
                    .get("tool_call_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                internal.push(Message {
                    role: Role::User,
                    text: String::new(),
                    tool_uses: vec![],
                    tool_results: vec![ToolResult {
                        tool_use_id: tid,
                        text: extract_content_text(m.get("content")),
                        is_error: false,
                    }],
                    step_index: Some(idx),
                });
            }
            _ => {
                internal.push(Message {
                    role: Role::User,
                    text: extract_content_text(m.get("content")),
                    tool_uses: vec![],
                    tool_results: vec![],
                    step_index: Some(idx),
                });
            }
        }
    }

    let opts = CompactOptions {
        preserve_recent_messages: keep_recent,
        ..Default::default()
    };
    let mut drop_ids: HashMap<String, String> = HashMap::new();
    if let Ok(comp) = compact_with_mode(&internal, None, &opts, mode) {
        for d in comp.decisions {
            if matches!(d.action, CallAction::DropCall | CallAction::DropResult) {
                drop_ids.insert(d.tool_use_id, d.tool);
            }
        }
    }

    let mut pruned_results = 0usize;
    let tail_start = msgs.len().saturating_sub(keep_recent);
    for (idx, m) in msgs.iter_mut().enumerate() {
        if idx >= tail_start {
            break;
        }
        if m.get("role").and_then(|x| x.as_str()) != Some("tool") {
            continue;
        }
        let tid = m
            .get("tool_call_id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let superseded = read_path_by_id.get(&tid).and_then(|(cidx, p)| {
            latest_path_msg
                .get(p)
                .filter(|&&last| last > *cidx)
                .map(|_| p.clone())
        });
        let dropped_tool = drop_ids.get(&tid).cloned();
        if superseded.is_none() && dropped_tool.is_none() {
            continue;
        }
        let cur = extract_content_text(m.get("content"));
        if cur.len() < 300 || cur.starts_with("[pruned by tokencrunch") || cur.starts_with("[superseded by") {
            continue;
        }
        let stub = if let Some(p) = superseded {
            format!("[superseded by later read/edit of {p} · {} chars pruned by tokencrunch]", cur.len())
        } else {
            format!("[pruned by tokencrunch · {} ({} chars)]", dropped_tool.unwrap_or_default(), cur.len())
        };
        if let Some(obj) = m.as_object_mut() {
            obj.insert("content".to_string(), json!(stub));
            pruned_results += 1;
        }
    }

    let pruned_images = age_out_images(msgs, 3);
    let bytes_after = serde_json::to_string(root).map(|s| s.len()).unwrap_or(bytes_before);
    ProxyPruneStats {
        pruned: pruned_results > 0 || pruned_images > 0,
        pruned_results,
        collapsed_edits: 0,
        pruned_images,
        bytes_before,
        bytes_after,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

fn age_out_images(msgs: &mut [Value], max_live: usize) -> usize {
    let mut coords: Vec<(usize, usize)> = Vec::new();
    for (mi, m) in msgs.iter().enumerate() {
        if let Some(arr) = m.get("content").and_then(|c| c.as_array()) {
            for (bi, b) in arr.iter().enumerate() {
                if matches!(
                    b.get("type").and_then(|x| x.as_str()),
                    Some("image" | "image_url")
                ) {
                    coords.push((mi, bi));
                }
            }
        }
    }
    let mut pruned = 0usize;
    if coords.len() > max_live {
        let drop_n = coords.len() - max_live;
        for (mi, bi) in coords.into_iter().take(drop_n) {
            if let Some(arr) = msgs[mi].get_mut("content").and_then(|c| c.as_array_mut()) {
                if let Some(slot) = arr.get_mut(bi) {
                    *slot = json!({
                        "type": "text",
                        "text": "[older image pruned by tokencrunch — re-read file if needed]"
                    });
                    pruned += 1;
                }
            }
        }
    }
    pruned
}

fn extract_path_val(v: &Value) -> Option<String> {
    for k in ["file_path", "path", "Path", "TargetFile"] {
        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

fn is_read_name(name: &str) -> bool {
    matches!(name, "Read" | "read" | "read_file" | "view_file")
}

fn is_edit_or_write_name(name: &str) -> bool {
    matches!(
        name,
        "Edit" | "Write" | "edit" | "write" | "edit_file" | "write_file"
    )
}

fn extract_content_text(v: Option<&Value>) -> String {
    let Some(c) = v else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        return arr
            .iter()
            .filter_map(|b| b.get("text").and_then(|x| x.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_anthropic_payload_reads_edits_and_images() {
        let mut req = json!({
            "model": "claude-sonnet-4-5",
            "messages": [
                {"role": "user", "content": "Fix NaN in solver.rs"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "tu1", "name": "Read", "input": {"file_path": "src/a.rs"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu1", "content": "x".repeat(4000)}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "tu2", "name": "Edit", "input": {"file_path": "src/a.rs", "old_string": "a\n".repeat(200), "new_string": "b\n".repeat(200)}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu2", "content": "ok"}]},
                {"role": "user", "content": [{"type": "image", "source": {"data": "1"}}]},
                {"role": "user", "content": [{"type": "image", "source": {"data": "2"}}]},
                {"role": "user", "content": [{"type": "image", "source": {"data": "3"}}]},
                {"role": "user", "content": [{"type": "image", "source": {"data": "4"}}]},
                {"role": "assistant", "content": "done"},
                {"role": "user", "content": "next"}
            ]
        });
        let st = prune_anthropic_payload(&mut req, 2, ScorerMode::Local);
        assert!(st.pruned);
        assert!(st.pruned_results >= 1);
        assert_eq!(st.collapsed_edits, 1);
        assert_eq!(st.pruned_images, 1);
        assert_eq!(req["messages"][2]["content"][0]["tool_use_id"], "tu1");
        assert!(req["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("superseded"));
        assert_eq!(req["messages"][5]["content"][0]["type"], "text");
        assert_eq!(req["messages"][8]["content"][0]["type"], "image");
    }

    #[test]
    fn prunes_openai_payload_preserving_tool_call_ids() {
        let mut req = json!({
            "model": "gpt-5",
            "messages": [
                {"role": "user", "content": "Fix solver"},
                {"role": "assistant", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"src/a.rs\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "z".repeat(4000)},
                {"role": "assistant", "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"src/a.rs\"}"}}]},
                {"role": "tool", "tool_call_id": "c2", "content": "ok"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "continue"}
            ]
        });
        let st = prune_openai_payload(&mut req, 2, ScorerMode::Local);
        assert!(st.pruned);
        assert_eq!(st.pruned_results, 1);
        assert_eq!(req["messages"][2]["tool_call_id"], "c1");
        assert!(req["messages"][2]["content"].as_str().unwrap().contains("superseded"));
    }
}
